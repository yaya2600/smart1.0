//! Phantom 外部构建脚本渲染。
//!
//! 方案 B：teamserver 仍然只部署在本机（Windows），Linux 构建机只负责编译。
//! 为了在构建机上编译出「能回连」的产物，脚本必须把与 teamserver 一致的
//! 回连地址、监听器 ECDH 公钥和初始化密钥以环境变量形式注入 cargo，
//! 由 agent 的 `option_env!` 在编译期固化进二进制。
//!
//! 安全边界：脚本体包含初始化密钥，属于敏感材料。渲染函数只负责拼文本，
//! 落盘位置、权限提示与审计由调用方处理；审计只允许记录键名，不能记录值。

/// 默认导出的脚本文件名。
pub(crate) const DEFAULT_BUILD_SCRIPT_NAME: &str = "phantom-build.sh";

/// 仓库根目录的兜底值：构建机把仓库放在家目录下时可直接执行。
const DEFAULT_REPO_PATH: &str = "$HOME/smart1.0";

/// 脚本里使用的 Rust 目标三元组，必须与团队现有的 Phantom 构建命令一致。
///
/// 用 glibc 动态目标而不是 musl 静态目标：Phantom 的截图与控制依赖运行时
/// `dlopen` 打开 libX11 / libXtst，musl 静态 ELF 没有动态加载器，会直接失效。
const PHANTOM_TARGET_TRIPLE: &str = "x86_64-unknown-linux-gnu";

/// 构建产物相对仓库根目录的路径。
const PHANTOM_ARTIFACT_RELATIVE: &str = "target/x86_64-unknown-linux-gnu/release/phantom";

/// 把任意文本转成可安全嵌入 bash 单引号字面量的形式。
///
/// bash 的单引号内不能出现单引号，标准写法是结束当前字面量、插入转义后的
/// 单引号、再重新开始字面量：`'` 变成 `'\''`。这样即使密钥里含引号、
/// 空格、`$` 或反引号，也不会被 shell 解释。
pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// 渲染完整的 Phantom 构建脚本。
///
/// * `listener_name` —— 仅用于脚本头注释，方便操作员确认产物归属。
/// * `env_vars` —— 已按编译顺序排好的 `PHANTOM_*` 环境变量。
/// * `ecdh_enabled` —— false 时追加提示：legacy/非 HTTP 监听器没有 ECDH 公钥，
///   产物仍可回连，但缺少 ECDH 会话保护。
pub fn render_phantom_build_script(
    listener_name: &str,
    env_vars: &[(String, String)],
    ecdh_enabled: bool,
) -> String {
    // 监听器名会进入脚本注释；换行和控制字符会截断注释并注入可执行语句，
    // 因此在拼接前统一压成空格。注释内容不参与任何变量赋值。
    let listener_label: String =
        listener_name.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    let mut script = String::new();
    script.push_str("#!/usr/bin/env bash\n");
    script.push_str("# SmartLink Phantom 构建脚本（由 master 导出）\n");
    script.push_str(&format!("# 监听器：{listener_label}\n"));
    script.push_str("#\n");
    script.push_str("# 安全提示：本文件包含初始化密钥（PHANTOM_INIT_SECRET），\n");
    script.push_str("# 请先执行 chmod 600，构建完成后立即删除。\n");
    script.push_str("#\n");
    script.push_str("# 用法：bash phantom-build.sh [仓库根目录]\n");
    script.push_str(&format!("#   不传参数时依次使用 $SMARTLINK_REPO、{DEFAULT_REPO_PATH}。\n"));
    script.push_str("#   构建机需要已安装 Rust，并执行过：\n");
    script.push_str(&format!("#     rustup target add {PHANTOM_TARGET_TRIPLE}\n"));
    script.push('\n');
    script.push_str("set -euo pipefail\n\n");
    script.push_str(&format!("REPO_ROOT=\"${{1:-${{SMARTLINK_REPO:-{DEFAULT_REPO_PATH}}}}}\"\n"));
    script.push_str("if [ ! -f \"$REPO_ROOT/Cargo.toml\" ]; then\n");
    script.push_str(
        "  echo \"错误：$REPO_ROOT 下没有 Cargo.toml，请把仓库路径作为第一个参数传入\" >&2\n",
    );
    script.push_str("  exit 1\n");
    script.push_str("fi\n\n");
    script.push_str("# ---- 以下变量由 teamserver 依据当前监听器配置生成，请勿手工改写 ----\n");

    for (key, value) in env_vars {
        script.push_str(&format!("export {key}={}\n", shell_single_quote(value)));
    }

    if !ecdh_enabled {
        script.push('\n');
        script.push_str("# 警告：该监听器为 legacy 模式（或非 HTTP 协议），未注入 ECDH 公钥。\n");
        script.push_str(
            "# 产物仍可回连，但握手过程没有 ECDH 会话保护，建议改用非 legacy HTTP 监听器。\n",
        );
    }

    script.push('\n');
    script.push_str("cd \"$REPO_ROOT\"\n");
    script.push_str(&format!(
        "cargo build --release -p phantom --target {PHANTOM_TARGET_TRIPLE}\n\n"
    ));
    script.push_str(&format!("ARTIFACT=\"$REPO_ROOT/{PHANTOM_ARTIFACT_RELATIVE}\"\n"));
    script.push_str("if [ ! -f \"$ARTIFACT\" ]; then\n");
    script.push_str("  echo \"错误：没有找到构建产物 $ARTIFACT\" >&2\n");
    script.push_str("  exit 1\n");
    script.push_str("fi\n");
    script.push_str("echo \"构建完成：$ARTIFACT\"\n");
    script.push_str("ls -l \"$ARTIFACT\"\n");
    script.push_str("echo \"请把该文件拷回 master 所在机器，用「导入载荷」登记。\"\n");
    script.push_str("echo \"完成后请删除本脚本：rm -f $0\"\n");
    script
}

/// 按监听器名生成下载文件名，只保留文件名安全字符。
///
/// 监听器名允许包含空格、斜杠等字符，直接拼进 `Content-Disposition`
/// 会造成响应头注入或非法文件名，因此这里做白名单过滤。
pub fn build_script_filename(listener_name: &str) -> String {
    const MAX_NAME_CHARS: usize = 48;
    let mut safe: String = listener_name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(MAX_NAME_CHARS)
        .collect();
    if safe.is_empty() {
        return DEFAULT_BUILD_SCRIPT_NAME.to_owned();
    }
    safe.push_str(".sh");
    format!("phantom-build-{safe}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quote_wraps_plain_value() {
        assert_eq!(shell_single_quote("abc"), "'abc'");
    }

    #[test]
    fn single_quote_escapes_embedded_quote() {
        // 结果在 bash 中等价于字面量 a'b，不会提前结束引号。
        assert_eq!(shell_single_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn script_contains_exports_and_build_command() {
        let env = vec![
            ("PHANTOM_CALLBACK_URL".to_owned(), "http://10.0.0.1:8080".to_owned()),
            ("PHANTOM_INIT_SECRET".to_owned(), "se'cret".to_owned()),
        ];
        let script = render_phantom_build_script("http-1", &env, true);
        assert!(script.starts_with("#!/usr/bin/env bash\n"));
        assert!(script.contains("export PHANTOM_CALLBACK_URL='http://10.0.0.1:8080'"));
        assert!(script.contains("export PHANTOM_INIT_SECRET='se'\\''cret'"));
        assert!(
            script.contains("cargo build --release -p phantom --target x86_64-unknown-linux-gnu")
        );
        assert!(!script.contains("未注入 ECDH 公钥"));
    }

    #[test]
    fn listener_name_cannot_break_out_of_header_comment() {
        let script = render_phantom_build_script("evil\nrm -rf /", &[], true);
        assert!(!script.contains("\nrm -rf /"), "newline must be neutralised");
        assert!(script.contains("# 监听器：evil rm -rf /"));
    }

    #[test]
    fn legacy_listener_script_warns_about_missing_ecdh() {
        let script = render_phantom_build_script("legacy", &[], false);
        assert!(script.contains("未注入 ECDH 公钥"));
    }

    #[test]
    fn filename_filters_unsafe_characters() {
        assert_eq!(build_script_filename("http-1"), "phantom-build-http-1.sh");
        assert_eq!(build_script_filename("../evil name"), "phantom-build-..evilname.sh");
        assert_eq!(build_script_filename("!!!"), DEFAULT_BUILD_SCRIPT_NAME);
    }
}
