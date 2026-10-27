//! workspace lint 一致性校验。
//!
//! `agent/specter` 与 `agent/phantom` 因为要单独放开/收紧 `unsafe_code`，
//! 无法使用 `[lints] workspace = true`（Cargo 禁止 workspace 继承与单条覆盖共存），
//! 只能把根 `Cargo.toml` 的 lint 表完整复制一份。本测试保证复制件不会漂移：
//! 根目录新增或修改 lint 时，必须同步这两个 crate，否则测试失败。
//!
//! 允许的唯一差异是 `unsafe_code`：specter 用 deny（Win32 FFI），
//! phantom 用 allow（ptrace/X11），其余条目必须逐项一致。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 解析指定 TOML 文件并返回根节点。
fn load_manifest(path: &Path) -> toml::Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("读取 {} 失败: {err}", path.display()));
    text.parse::<toml::Value>().unwrap_or_else(|err| panic!("解析 {} 失败: {err}", path.display()))
}

/// 取出 `table[key]` 下的子表，转成可比较的字符串映射。
///
/// 缺失时返回空表：调用方随后会因“期望非空、实际为空”而失败，
/// 错误信息比直接 panic 更清楚。
fn lint_table(root: &toml::Value, table: &str, key: &str) -> BTreeMap<String, String> {
    root.get(table)
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_table())
        .map(|entries| {
            entries
                .iter()
                .map(|(name, value)| {
                    let rendered =
                        value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
                    (name.clone(), rendered)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// workspace 根目录（本测试位于 `<root>/common/tests/`）。
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("common 目录必须有父目录").to_path_buf()
}

/// 对单个 agent crate 执行一致性比对。
///
/// `unsafe_code` 允许不同（见文件头说明），其余 lint 必须与 workspace 完全相同。
fn assert_crate_matches_workspace(crate_manifest: &Path) {
    let workspace = load_manifest(&workspace_root().join("Cargo.toml"));
    let crate_toml = load_manifest(crate_manifest);

    for (section, key) in [("lints", "rust"), ("lints", "clippy")] {
        let expected = lint_table(
            &workspace.get("workspace").unwrap_or(&toml::Value::Boolean(false)),
            section,
            key,
        );
        assert!(!expected.is_empty(), "根 Cargo.toml 的 [{section}.{key}] 不应为空");

        let actual = lint_table(&crate_toml, section, key);
        for (name, value) in &expected {
            if key == "rust" && name == "unsafe_code" {
                // specter / phantom 各自放开安全策略，由 crate 注释说明原因。
                continue;
            }
            let got = actual
                .get(name)
                .unwrap_or_else(|| panic!("{} 缺少 lint `{name}`", crate_manifest.display()));
            assert_eq!(
                got,
                value,
                "{} 的 lint `{name}` 与 workspace 不一致",
                crate_manifest.display()
            );
        }

        let extra: Vec<&String> =
            actual.keys().filter(|name| !expected.contains_key(*name)).collect();
        assert!(
            extra.is_empty(),
            "{} 存在 workspace 未定义的 lint: {extra:?}",
            crate_manifest.display()
        );
    }

    // unsafe_code 的具体取值单独锁定，防止误改成 forbid 后编译失败或悄悄放松。
    let rust_lints = lint_table(&crate_toml, "lints", "rust");
    let unsafe_code = rust_lints
        .get("unsafe_code")
        .unwrap_or_else(|| panic!("{} 缺少 unsafe_code", crate_manifest.display()));
    let expected_unsafe = match crate_manifest
        .parent()
        .and_then(|dir| dir.file_name())
        .and_then(|name| name.to_str())
    {
        Some("specter") => "deny",
        Some("phantom") => "allow",
        other => panic!("未登记的 agent crate: {other:?}"),
    };
    assert_eq!(
        unsafe_code,
        expected_unsafe,
        "{} 的 unsafe_code 应为 {expected_unsafe}",
        crate_manifest.display()
    );
}

/// specter 的 lint 表必须与 workspace 同步。
#[test]
fn specter_lints_match_workspace() {
    let root = workspace_root();
    assert_crate_matches_workspace(&root.join("agent/specter/Cargo.toml"));
}

/// phantom 的 lint 表必须与 workspace 同步。
#[test]
fn phantom_lints_match_workspace() {
    let root = workspace_root();
    assert_crate_matches_workspace(&root.join("agent/phantom/Cargo.toml"));
}
