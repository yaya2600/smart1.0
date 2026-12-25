//! 纯函数级回归：路径推导与屏幕 UDP 绑定地址解析。
//!
//! 这些用例刻意不碰数据库和网络，只验证装配阶段最容易被改坏的字符串/端口逻辑。

use std::path::{Path, PathBuf};

use smartlink_core::screen_udp::DEFAULT_SCREEN_UDP_PORT;

use super::paths::{master_key_path, resolve_database_path};
use super::screen::parse_screen_udp_bind;

/// 未设置绑定地址时使用默认值，且不标记回退。
#[test]
fn parse_screen_udp_bind_defaults_when_absent() {
    let outcome = parse_screen_udp_bind(None);
    assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
    assert!(!outcome.used_fallback);
}

/// 合法地址被原样采纳。
#[test]
fn parse_screen_udp_bind_accepts_valid_address() {
    let outcome = parse_screen_udp_bind(Some("127.0.0.1:2601"));
    assert_eq!(outcome.addr.to_string(), "127.0.0.1:2601");
    assert!(!outcome.used_fallback);
}

/// 非法地址回退默认值并标记回退。
#[test]
fn parse_screen_udp_bind_accepts_ipv6_literal_and_unbracketed_forms() {
    let bracketed = parse_screen_udp_bind(Some("[::1]:2601"));
    assert!(!bracketed.used_fallback);
    assert_eq!(bracketed.addr.to_string(), "[::1]:2601");

    let wildcard = parse_screen_udp_bind(Some("[::]:2601"));
    assert!(!wildcard.used_fallback);
    assert!(wildcard.addr.is_ipv6());
    assert_eq!(wildcard.addr.port(), 2601);

    // 兼容用户写裸 IPv6 + 端口：按最后一个冒号切分后解析为 SocketAddr。
    let bare = parse_screen_udp_bind(Some("::1:2601"));
    assert!(!bare.used_fallback);
    assert_eq!(bare.addr.to_string(), "[::1]:2601");
}

#[test]
fn parse_screen_udp_bind_falls_back_on_invalid_address() {
    let outcome = parse_screen_udp_bind(Some("not-an-address"));
    assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
    assert!(outcome.used_fallback);
}

/// 空串同样按非法处理。
#[test]
fn parse_screen_udp_bind_falls_back_on_empty_string() {
    let outcome = parse_screen_udp_bind(Some(""));
    assert_eq!(outcome.addr.port(), DEFAULT_SCREEN_UDP_PORT);
    assert!(outcome.used_fallback);
}

/// 主密钥文件与数据库同目录、同文件名前缀，后缀为 .key。
#[test]
fn master_key_path_appends_key_suffix() {
    let key_path = master_key_path(Path::new("/tmp/red-cell.sqlite"));
    assert_eq!(key_path, PathBuf::from("/tmp/red-cell.sqlite.key"));
}

/// 未显式指定数据库路径时，落在数据目录下的固定文件名。
#[test]
fn resolve_database_path_uses_default_file_name() {
    let path = resolve_database_path(Path::new("/tmp/data"), None);
    assert_eq!(path, PathBuf::from("/tmp/data/smartlink.sqlite"));
}

/// 显式指定的数据库路径优先于推导值。
#[test]
fn resolve_database_path_prefers_configured_value() {
    let configured = PathBuf::from("/data/custom.db");
    let path = resolve_database_path(Path::new("/tmp/data"), Some(&configured));
    assert_eq!(path, configured);
}
