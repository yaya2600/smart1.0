//! Phantom 交叉编译相关的纯函数测试。
//!
//! 这里只测不依赖真实工具链的分支：目标三元组选择、zig 路径解析优先级。
//! 真正的编译行为由 `build/` 下的集成用例覆盖。

use std::ffi::OsStr;

use super::*;

/// 当前平台下 zig 可执行文件的文件名（Windows 带 .exe，其余不带）。
fn zig_filename() -> &'static str {
    if cfg!(windows) { "zig.exe" } else { "zig" }
}

#[test]
fn phantom_target_uses_gnu_on_linux_host() {
    assert_eq!(phantom_target_triple(true), "x86_64-unknown-linux-gnu");
}

#[test]
fn phantom_target_uses_glibc_zig_on_non_linux_host() {
    // 非 Linux 主机走 zig 交叉链接的 glibc 目标；不能用 musl 静态目标，
    // 否则 dlopen 不可用，X11 截图与屏幕控制全部失效。
    assert_eq!(phantom_target_triple(false), "x86_64-unknown-linux-gnu.2.17");
}

#[test]
fn cargo_artifact_triple_strips_glibc_suffix() {
    // cargo-zigbuild 的 `.2.17` 只作用于链接参数，产物目录不带后缀。
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-gnu.2.17"), "x86_64-unknown-linux-gnu");
}

#[test]
fn cargo_artifact_triple_keeps_plain_targets() {
    // 不带 glibc 后缀的目标（含 musl）原样返回，避免误改正常路径。
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-musl"), "x86_64-unknown-linux-musl");
    assert_eq!(cargo_artifact_triple("x86_64-unknown-linux-gnu"), "x86_64-unknown-linux-gnu");
}

#[test]
fn resolve_zig_path_prefers_explicit_env_file() {
    let explicit = tempfile::tempdir().expect("explicit dir");
    let explicit_zig = explicit.path().join("zig-custom");
    std::fs::write(&explicit_zig, b"fake").expect("explicit zig");

    let from_path = tempfile::tempdir().expect("path dir");
    std::fs::write(from_path.path().join(zig_filename()), b"fake").expect("path zig");

    let search = OsStr::new(from_path.path().to_str().expect("utf8"));
    let resolved = resolve_zig_path(Some(explicit_zig.as_os_str()), Some(search))
        .expect("explicit env file should win");
    assert_eq!(resolved, explicit_zig);
}

#[test]
fn resolve_zig_path_falls_back_to_path_entries() {
    let empty = tempfile::tempdir().expect("empty dir");
    let with_zig = tempfile::tempdir().expect("zig dir");
    let zig = with_zig.path().join(zig_filename());
    std::fs::write(&zig, b"fake").expect("path zig");

    let search = std::env::join_paths([empty.path(), with_zig.path()]).expect("join paths");
    let resolved =
        resolve_zig_path(None, Some(search.as_os_str())).expect("PATH fallback should find zig");
    assert_eq!(resolved, zig);
}

#[test]
fn resolve_zig_path_returns_none_when_absent() {
    let empty = tempfile::tempdir().expect("empty dir");
    let search = OsStr::new(empty.path().to_str().expect("utf8"));
    assert!(resolve_zig_path(None, Some(search)).is_none());
    assert!(resolve_zig_path(None, None).is_none());
}

#[test]
fn resolve_zig_path_ignores_missing_env_file() {
    let empty = tempfile::tempdir().expect("empty dir");
    let missing = empty.path().join("no-such-zig");
    let search = OsStr::new(empty.path().to_str().expect("utf8"));
    assert!(resolve_zig_path(Some(missing.as_os_str()), Some(search)).is_none());
}
