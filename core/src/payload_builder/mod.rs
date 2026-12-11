//! Havoc-compatible Demon payload compilation support.

mod build_defs;
mod cache;
mod compiler;
mod config_values;
mod demon;
mod demon_config;
pub mod ecdh;
mod formats;
mod pe_patch;
pub mod rust_agent;
mod toolchain;

pub use cache::PayloadCache;
use cache::{compute_cache_key, source_fingerprint};
pub use compiler::parse_compiler_diagnostic;
use demon_config::{
    demon_config_for_rust_agent_build, merged_request_config, pack_config,
    validate_rust_agent_amsi_etw,
};
use formats::{Architecture, OutputFormat};
pub use toolchain::ToolchainVersion;
use toolchain::{
    GCC_MIN_VERSION, NASM_MIN_VERSION, Toolchain, find_in_path_or_common_locations,
    parse_gcc_version, parse_nasm_version, resolve_executable, run_version_command,
    verify_tool_version_with,
};

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use red_cell_common::ListenerConfig;
use red_cell_common::config::{BinaryConfig, DemonConfig, JobExecutionMode, Profile};
use red_cell_common::operator::{BuildPayloadRequestInfo, CompilerDiagnostic};
use red_cell_common::payload_manifest::{PayloadManifest, encode_manifest, hash_init_secret};
use tempfile::TempDir;
use thiserror::Error;

/// 当前 teamserver 主机是否具备 Phantom 的构建条件。
///
/// Phantom 的产物固定是 x86_64 Linux 可执行文件（依赖 ptrace / procfs / X11
/// 等 Linux 内核接口，无法用运行时分支绕开）。构建路径分两种：
/// - Linux 主机：直接调用系统 cargo 编译（目标 `x86_64-unknown-linux-gnu`）；
/// - Windows / macOS 主机：用 zig 当交叉链接器
///   （`cargo zigbuild --target x86_64-unknown-linux-gnu.2.17`）产出动态 ELF，
///   依赖目标机 glibc ≥ 2.17。
///
/// 这里不用 musl 静态目标：musl 静态可执行文件没有动态加载器，Phantom 的
/// 截图与控制依赖 `dlopen` 打开 libX11 / libXtst，静态版必然失败。
///
/// 因此非 Linux 主机只有在能找到 zig 时才具备构建条件。
/// 能力查询接口与真正的构建入口必须共用这一判断，否则界面会显示可用、
/// 提交后才报错。
pub fn phantom_build_supported_on_current_host() -> bool {
    cfg!(target_os = "linux") || zig_executable_path().is_some()
}

/// 定位 zig 可执行文件，供非 Linux 主机的 Phantom 交叉编译使用。
///
/// 查找顺序：
/// 1. `ZIG` 环境变量指向的文件；
/// 2. 进程 PATH 里的 `zig` / `zig.exe`；
/// 3. （仅 Windows）用户级环境变量 `HKCU\Environment` 的 `ZIG`，再看其 `Path`。
///
/// 第 3 步不能省：进程的环境变量块是启动那一瞬间的快照，从资源管理器启动
/// 的程序看不到之后才写入的用户级变量。少了它就会出现「zig 装好了、命令行
/// 里 echo 也有值，程序仍报未找到 zig」这种自相矛盾的现象。
///
/// 找不到时返回 `None`，由调用方决定降级或报错。
/// zig 在这里只承担“链接器 + libc 提供者”的角色：Rust 侧仍由 rustc 编译，
/// 由 zig 把它与 glibc 交叉链接成 Linux 动态 ELF（glibc 下限 2.17）。
pub fn zig_executable_path() -> Option<PathBuf> {
    /// 允许用户显式指定 zig 路径的环境变量名。
    const ZIG_PATH_ENV: &str = "ZIG";

    if let Some(found) = resolve_zig_path(
        std::env::var_os(ZIG_PATH_ENV).as_deref(),
        std::env::var_os("PATH").as_deref(),
    ) {
        return Some(found);
    }

    #[cfg(windows)]
    if let Some(found) = windows_user_env_zig() {
        return Some(found);
    }

    None
}

/// `cargo zigbuild` 子命令是否可用，即 `cargo-zigbuild` 是否已安装。
///
/// Phantom 在非 Linux 主机上的构建命令是 `cargo zigbuild`：zig 提供 libc 与
/// 链接器，`cargo-zigbuild` 负责把它接进 cargo。缺任何一个都产不出动态 ELF，
/// 所以两者分开检查、分开报错，用户才知道该补哪一个。
pub fn cargo_zigbuild_available() -> bool {
    find_in_path_or_common_locations("cargo-zigbuild").is_some()
}

/// 从 Windows 用户级环境变量（注册表 `HKCU\Environment`）里找 zig。
///
/// 只作为进程环境块的后备来源：先看 `ZIG`，再看用户 `Path`。
/// 两条都读不到时返回 `None`。
#[cfg(windows)]
fn windows_user_env_zig() -> Option<PathBuf> {
    if let Some(raw) = windows_user_env_value("ZIG") {
        let candidate = PathBuf::from(expand_windows_percent_vars(&raw));
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let user_path = windows_user_env_value("Path")?;
    let expanded = expand_windows_percent_vars(&user_path);
    resolve_zig_path(None, Some(OsStr::new(&expanded)))
}

/// 读取 `HKCU\Environment` 下单个变量的值。
///
/// 用系统自带的 `reg query`，不引入注册表 crate：只有在进程环境块里找不到
/// zig 时才调一次，开销可忽略，也避免为一个后备分支新增平台依赖。
#[cfg(windows)]
fn windows_user_env_value(name: &str) -> Option<String> {
    let output = std::process::Command::new("reg")
        .args(["query", "HKCU\\Environment", "/v", name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // reg 输出的标题部分按系统代码页编码，变量值本身（路径）是 ASCII；
    // 有损解码足够用，也不会因为个别中文标题字节而整段失败。
    let text = String::from_utf8_lossy(&output.stdout);
    parse_reg_query_value(&text, name)
}

/// 纯函数：从 `reg query` 的输出里取出指定变量名的值。
///
/// 输出形如（变量名与类型标记之间是制表符或空格）：
/// ```text
/// HKEY_CURRENT_USER\Environment
///     ZIG    REG_SZ    C:\Program Files\Python315\Lib\site-packages\ziglang\zig.exe
/// ```
/// 变量名按 Windows 规则大小写不敏感；值部分允许含空格，所以不能用
/// `split_whitespace` 拼接，而是按类型标记的位置整段截取。
#[cfg(windows)]
fn parse_reg_query_value(output: &str, name: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim_start();
        let mut tokens = trimmed.split_whitespace();
        let Some(first) = tokens.next() else {
            continue;
        };
        if !first.eq_ignore_ascii_case(name) {
            continue;
        }
        let Some(kind) = tokens.next() else {
            continue;
        };
        // 类型标记一定是 REG_SZ / REG_EXPAND_SZ 这类；不是就当没匹配上。
        if !kind.starts_with("REG_") {
            continue;
        }
        let value_start = trimmed.find(kind)? + kind.len();
        return Some(trimmed[value_start..].trim().to_owned());
    }
    None
}

/// 展开 Windows 风格路径里的 `%VAR%`。
///
/// 用户环境变量常写成 `%USERPROFILE%\...` 这种形式（注册表里类型为
/// `REG_EXPAND_SZ`）。未知变量原样保留，避免把路径越改越错。
#[cfg(windows)]
fn expand_windows_percent_vars(raw: &str) -> String {
    let mut expanded = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        expanded.push_str(&rest[..start]);
        let after_percent = &rest[start + 1..];
        let Some(end) = after_percent.find('%') else {
            // 落单的 % 不是变量引用，原样保留。
            expanded.push('%');
            expanded.push_str(after_percent);
            return expanded;
        };
        let variable_name = &after_percent[..end];
        match std::env::var(variable_name) {
            Ok(value) => expanded.push_str(&value),
            Err(_) => {
                expanded.push('%');
                expanded.push_str(variable_name);
                expanded.push('%');
            }
        }
        rest = &after_percent[end + 1..];
    }
    expanded.push_str(rest);
    expanded
}

/// 纯函数：把「环境变量值 + PATH 内容」解析成 zig 可执行文件路径。
///
/// 抽成纯函数是为了让测试可以注入假路径，而不是改动进程级环境变量
/// （测试并行跑时会互相覆盖 `ZIG` / `PATH`）。
/// 规则与 [`zig_executable_path`] 一致：`ZIG` 指向的文件优先，其次按 PATH 顺序查找。
fn resolve_zig_path(env_value: Option<&OsStr>, search_path: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(raw) = env_value {
        let candidate = PathBuf::from(raw);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // Windows 下可执行文件带 .exe 后缀，其余平台不带。
    let executable_name = if cfg!(windows) { "zig.exe" } else { "zig" };
    std::env::split_paths(search_path?)
        .map(|directory| directory.join(executable_name))
        .find(|candidate| candidate.is_file())
}

/// 纯函数：按构建主机类型选择 Phantom 的目标三元组。
///
/// - Linux 主机：`x86_64-unknown-linux-gnu`，直接用系统 cargo 编译；
/// - 其它主机：`x86_64-unknown-linux-gnu.2.17`，由 zig 交叉链接到 glibc。
///
/// 为什么不再用 musl 静态目标：Phantom 的截图（`x11-dl`）和屏幕控制
/// （XTest）都靠运行时 `dlopen` 打开 `libX11.so.6` / `libXtst.so.6`，
/// 而 musl 静态链接的可执行文件没有动态加载器，`dlopen` 必然失败——
/// 表现为日志里的 `no screenshot tool available`，屏幕控制则完全静默无效。
/// glibc 目标自带 `ld-linux`，`dlopen` 正常工作；`.2.17` 是 cargo-zigbuild
/// 的 glibc 下限标记，产物最高只要求 GLIBC_2.17（CentOS 7 / Debian 8
/// 及以上均可运行），兼容面足够。
///
/// 传入布尔值而不是直接读 `cfg!`，是为了让两条分支都能被单测覆盖。
fn phantom_target_triple(host_is_linux: bool) -> &'static str {
    if host_is_linux { "x86_64-unknown-linux-gnu" } else { PHANTOM_ZIG_GLIBC_TARGET }
}

/// 非 Linux 主机用 zig 交叉编译 Phantom 时传给 cargo-zigbuild 的目标。
///
/// 后缀 `.2.17` 是 cargo-zigbuild 的 glibc 版本语法：只影响链接参数，
/// 产物目录仍是不带后缀的 `x86_64-unknown-linux-gnu`，见
/// [`cargo_artifact_triple`]。
const PHANTOM_ZIG_GLIBC_TARGET: &str = "x86_64-unknown-linux-gnu.2.17";

/// 纯函数：把 cargo-zigbuild 的带 glibc 后缀目标还原成 cargo 实际使用的
/// 产物目录名。
///
/// `cargo zigbuild --target x86_64-unknown-linux-gnu.2.17` 的输出落在
/// `target/x86_64-unknown-linux-gnu/release/`；后缀只作用于链接器参数。
/// 拼接产物路径时若不剥掉 `.x.y`，读文件会直接报 not found。
fn cargo_artifact_triple(target_triple: &str) -> &str {
    match target_triple.find("-gnu.") {
        Some(position) => &target_triple[..position + "-gnu".len()],
        None => target_triple,
    }
}

/// Incremental console output emitted while building a Demon payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildProgress {
    /// Havoc-style message severity label.
    pub level: String,
    /// Human-readable build output.
    pub message: String,
}

/// Compiled Demon payload bytes and metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadArtifact {
    /// Final payload bytes returned to the operator.
    pub bytes: Vec<u8>,
    /// Suggested output filename.
    pub file_name: String,
    /// Echoed output format string.
    pub format: String,
    /// For Archon DLL/ReflectiveDll builds: the randomized export function name
    /// (e.g. `Arc3f8b1a…`).  `None` for all other formats and agent types.
    /// Callers that invoke the DLL explicitly (rundll32, loaders) must use this
    /// name rather than the well-known `Start` identifier.
    pub export_name: Option<String>,
}

/// Errors returned by the Demon payload builder.
#[derive(Debug, Error)]
pub enum PayloadBuildError {
    /// A required compiler, source tree, or template file is unavailable.
    #[error("payload build tooling is unavailable: {message}")]
    ToolchainUnavailable { message: String },
    /// The request payload or selected listener is not supported.
    #[error("invalid payload build request: {message}")]
    InvalidRequest { message: String },
    /// JSON in the operator request could not be parsed.
    #[error("failed to parse payload build configuration: {0}")]
    InvalidConfigJson(#[from] serde_json::Error),
    /// An I/O operation failed while compiling or reading artifacts.
    #[error("payload build I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// A compiler process exited unsuccessfully.
    #[error("payload build command failed: {command}{}", format_stderr_preview(stderr_tail))]
    CommandFailed {
        command: String,
        /// Structured diagnostics parsed from the compiler's stderr output.
        diagnostics: Vec<CompilerDiagnostic>,
        /// First N lines of the compiler's raw stderr — captured so operators
        /// can see fatal errors (missing headers, linker failures, etc.) that
        /// do not match the `filename:line:col: severity: message` diagnostic
        /// pattern and are therefore absent from `diagnostics`.
        stderr_tail: Vec<String>,
    },
}

/// Maximum number of stderr lines captured in `PayloadBuildError::CommandFailed`.
///
/// Chosen so that the first fatal error is almost always included without
/// flooding websocket clients with an entire verbose build log.
pub(crate) const MAX_STDERR_TAIL_LINES: usize = 50;

/// Format a short preview of captured stderr lines for error display.
///
/// Returns an empty string when `stderr_tail` is empty so the base error
/// message renders unchanged. Otherwise appends ` — stderr: <line 1> | ...` using
/// the first five error / fatal / note lines (falling back to the last five
/// non-empty lines) so a one-line `.to_string()` still names the root cause.
fn format_stderr_preview(stderr_tail: &[String]) -> String {
    // 构建器的致命错误可能出现在输出中段（cargo 会先编译数百个依赖，
    // 最后只剩一句 “could not compile xxx”，看不出根因）。优先摘取
    // 前 5 条 error / fatal / note 行，用它们定位真正原因；若输出里没有
    // 显式错误关键字，再回退到末尾 5 行。
    let non_empty: Vec<&str> =
        stderr_tail.iter().filter(|line| !line.trim().is_empty()).map(String::as_str).collect();
    let mut selected: Vec<&str> = non_empty
        .iter()
        .copied()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error") || lower.contains("fatal") || lower.contains("note:")
        })
        .take(5)
        .collect();
    if selected.is_empty() {
        let start = non_empty.len().saturating_sub(5);
        selected = non_empty[start..].to_vec();
    }
    if selected.is_empty() {
        String::new()
    } else {
        format!(" — stderr: {}", selected.join(" | "))
    }
}

/// Teamserver service responsible for compiling Havoc-compatible Demon payloads.
#[derive(Clone, Debug)]
pub struct PayloadBuilderService {
    pub(crate) inner: Arc<PayloadBuilderInner>,
}

/// Per-request agent identity passed through the private build pipeline.
struct AgentBuildContext<'a> {
    /// Lowercase agent name used in output file names (e.g. `"demon"`, `"archon"`).
    name: &'a str,
    /// Root of the agent C/ASM source tree to compile.
    source_root: &'a Path,
}

#[derive(Clone, Debug)]
pub(crate) struct PayloadBuilderInner {
    toolchain: Toolchain,
    source_root: PathBuf,
    /// Source root for the Archon agent fork — points at `agent/archon/`.
    archon_source_root: PathBuf,
    /// Source root for the Phantom Rust agent — points at `agent/phantom/`.
    phantom_source_root: PathBuf,
    /// Source root for the Specter Rust agent — points at `agent/specter/`.
    specter_source_root: PathBuf,
    shellcode_x64_template: PathBuf,
    shellcode_x86_template: PathBuf,
    /// Pre-compiled DllLdr position-independent loader (x64 only).
    /// Prepended to the Demon DLL to produce the Raw Shellcode format.
    dllldr_x64_template: PathBuf,
    /// C source template compiled standalone for the Staged Shellcode format.
    stager_template: PathBuf,
    default_demon: DemonConfig,
    /// 启动期工具链不可用时的真实原因；Some 表示服务处于降级状态。
    unavailable_reason: Option<String>,
    binary_patch: Option<BinaryConfig>,
    pub(crate) cache: PayloadCache,
}

impl PayloadBuilderService {
    /// Resolve the MinGW/NASM toolchain and Havoc payload source tree from `profile`.
    pub fn from_profile(profile: &Profile) -> Result<Self, PayloadBuildError> {
        let repo_root = workspace_root()?;
        Self::from_profile_with_repo_root(profile, &repo_root)
    }

    fn from_profile_with_repo_root(
        profile: &Profile,
        repo_root: &Path,
    ) -> Result<Self, PayloadBuildError> {
        Self::from_profile_with_repo_root_impl(profile, repo_root, run_version_command)
    }

    /// Inner constructor that accepts a custom version-output function so that
    /// tests can avoid subprocess spawns entirely.
    fn from_profile_with_repo_root_impl(
        profile: &Profile,
        repo_root: &Path,
        version_output_fn: fn(&Path) -> Result<String, PayloadBuildError>,
    ) -> Result<Self, PayloadBuildError> {
        let build = profile.teamserver.build.as_ref();

        let compiler_x64 = resolve_executable(
            build.and_then(|config| config.compiler64.as_deref()),
            "x86_64-w64-mingw32-gcc",
            Some(repo_root),
        )?;
        let compiler_x64_version = verify_tool_version_with(
            &compiler_x64,
            parse_gcc_version,
            &GCC_MIN_VERSION,
            version_output_fn,
        )?;

        let compiler_x86 = resolve_executable(
            build.and_then(|config| config.compiler86.as_deref()),
            "i686-w64-mingw32-gcc",
            Some(repo_root),
        )?;
        let compiler_x86_version = verify_tool_version_with(
            &compiler_x86,
            parse_gcc_version,
            &GCC_MIN_VERSION,
            version_output_fn,
        )?;

        let nasm = resolve_executable(
            build.and_then(|config| config.nasm.as_deref()),
            "nasm",
            Some(repo_root),
        )?;
        let nasm_version = verify_tool_version_with(
            &nasm,
            parse_nasm_version,
            &NASM_MIN_VERSION,
            version_output_fn,
        )?;

        tracing::info!(
            compiler_x64 = %compiler_x64.display(),
            compiler_x64_version = %compiler_x64_version,
            compiler_x86 = %compiler_x86.display(),
            compiler_x86_version = %compiler_x86_version,
            nasm = %nasm.display(),
            nasm_version = %nasm_version,
            "payload build toolchain discovered and verified"
        );

        let toolchain = Toolchain {
            compiler_x64,
            compiler_x64_version,
            compiler_x86,
            compiler_x86_version,
            nasm,
            nasm_version,
        };

        let source_root = repo_root.join("agent/demon");
        let archon_source_root = repo_root.join("agent/archon");
        // Shellcode / DllLdr 模板已独立沉淀到 payloads/templates/，
        // Archon 构建不再依赖 agent/demon/ 目录。
        let shellcode_x64_template = repo_root.join("payloads/templates/Shellcode.x64.bin");
        let shellcode_x86_template = repo_root.join("payloads/templates/Shellcode.x86.bin");
        let dllldr_x64_template = repo_root.join("payloads/templates/DllLdr.x64.bin");
        let stager_template = repo_root.join("payloads/templates/MainStager.c");

        for required_path in [
            &archon_source_root,
            &shellcode_x64_template,
            &shellcode_x86_template,
            &dllldr_x64_template,
            &stager_template,
        ] {
            if !required_path.exists() {
                return Err(PayloadBuildError::ToolchainUnavailable {
                    message: format!("required payload asset missing: {}", required_path.display()),
                });
            }
        }

        // Archon/Phantom/Specter source roots are optional at startup — they
        // may not be present on all developer machines.  A missing source tree
        // is only an error when an operator actually requests that agent type.
        let phantom_source_root = repo_root.join("agent/phantom");
        let specter_source_root = repo_root.join("agent/specter");

        let cache = PayloadCache::new(repo_root.join("target/payload-cache"));

        Ok(Self {
            inner: Arc::new(PayloadBuilderInner {
                toolchain,
                source_root,
                archon_source_root,
                phantom_source_root,
                specter_source_root,
                shellcode_x64_template,
                shellcode_x86_template,
                dllldr_x64_template,
                stager_template,
                default_demon: profile.demon.clone(),
                unavailable_reason: None,
                binary_patch: profile.demon.binary.clone(),
                cache,
            }),
        })
    }

    /// Compile a Demon payload for `listener` using the operator `request`.
    ///
    /// If a cached artifact exists for the same inputs, the compilation is
    /// skipped and the cached bytes are returned immediately.
    /// Build a payload artifact for the given listener and request.
    ///
    /// `ecdh_pub_key` — X25519 public key to embed in Archon builds targeting
    /// non-legacy listeners.  When `Some`, the compiler receives
    /// `-DARCHON_ECDH_MODE` and `-DARCHON_LISTENER_PUBKEY={…}` so the agent
    /// performs ECDH instead of sending the AES session key in plaintext.
    /// Ignored for Demon, Phantom, and Specter builds.
    pub async fn build_payload<F>(
        &self,
        listener: &ListenerConfig,
        request: &BuildPayloadRequestInfo,
        ecdh_pub_key: Option<[u8; 32]>,
        mut progress: F,
    ) -> Result<PayloadArtifact, PayloadBuildError>
    where
        F: FnMut(BuildProgress),
    {
        // 启动时工具链校验失败就直接返回保存的真实原因。否则降级构建器会继续
        // 走到配置合并，报出 “Sleep is undefined” 这类次生错误，掩盖真正的工具链问题。
        if let Some(reason) = &self.inner.unavailable_reason {
            return Err(PayloadBuildError::ToolchainUnavailable { message: reason.clone() });
        }

        // Resolve the agent name and source root for this build request.
        let agent_type = request.agent_type.trim();

        // Phantom and Specter are Rust agents with a fundamentally different
        // build pipeline (cargo build instead of C/ASM cross-compilation).
        // Route them to the dedicated Rust-agent builder and return early.
        match agent_type {
            "Phantom" => {
                let merged =
                    merged_request_config(&request.config, "phantom", &self.inner.default_demon)?;
                let demon = demon_config_for_rust_agent_build(&merged, &self.inner.default_demon)?;
                // Phantom 目标平台固定 x86_64 Linux，但链接方式按构建主机区分：
                // Linux 主机直接用系统 cargo 编译 glibc 目标；其它主机用 zig
                // 交叉链接到 glibc 2.17 动态 ELF（不用 musl 静态版，否则 dlopen
                // 失效，截图与屏幕控制全部不可用）。
                let phantom_target = phantom_target_triple(cfg!(target_os = "linux"));
                return self
                    .build_rust_agent(
                        listener,
                        "phantom",
                        &self.inner.phantom_source_root,
                        phantom_target,
                        "",
                        ecdh_pub_key,
                        &demon,
                        &mut progress,
                    )
                    .await;
            }
            "Specter" => {
                let merged =
                    merged_request_config(&request.config, "specter", &self.inner.default_demon)?;
                let demon = demon_config_for_rust_agent_build(&merged, &self.inner.default_demon)?;
                // Specter 构建期固定 hwbp，运行期硬件断点装不上会自动降级补丁；
                // 这里保留守卫调用，防止将来某个 Rust agent 缺模式时悄悄编出假载荷。
                validate_rust_agent_amsi_etw("specter", &demon)?;
                return self
                    .build_rust_agent(
                        listener,
                        "specter",
                        &self.inner.specter_source_root,
                        "x86_64-pc-windows-gnu",
                        ".exe",
                        ecdh_pub_key,
                        &demon,
                        &mut progress,
                    )
                    .await;
            }
            _ => {}
        }

        let (agent_name, source_root) = match agent_type {
            "Demon" => ("demon", &self.inner.source_root),
            "Archon" => {
                if !self.inner.archon_source_root.exists() {
                    return Err(PayloadBuildError::ToolchainUnavailable {
                        message: format!(
                            "Archon source tree not found at {}",
                            self.inner.archon_source_root.display()
                        ),
                    });
                }
                ("archon", &self.inner.archon_source_root)
            }
            other => {
                return Err(PayloadBuildError::InvalidRequest {
                    message: format!("unsupported agent type `{other}`"),
                });
            }
        };

        let architecture = Architecture::parse(&request.arch)?;
        let format = OutputFormat::parse(&request.format)?;

        // The staged shellcode stager does not embed a Demon config — it only
        // needs the listener connection parameters.  Route it to a
        // separate fast path that bypasses pack_config entirely.
        if format == OutputFormat::StagedShellcode {
            return self
                .build_staged_payload(listener, architecture, &request.format, &mut progress)
                .await;
        }

        let config = merged_request_config(&request.config, agent_name, &self.inner.default_demon)?;

        // Compute the packed config bytes that will be embedded in the compiled
        // binary. Using these as part of the cache key ensures that any change
        // to the listener or demon configuration produces a distinct cache entry.
        let config_bytes = pack_config(listener, &config, agent_name)?;

        // Archon 的 magic 已改为由构建输入确定性派生（见 build_defs::archon），
        // 同一份配置总是编出同样的字节，因此 EXE / Service EXE / Shellcode /
        // Raw Shellcode 都可以安全复用缓存。
        //
        // 唯一例外是 DLL / 反射 DLL：每次构建都会随机化导出名，调用方（rundll32、
        // 外部 loader）必须拿到本次构建的 export_name，而缓存条目只保存字节，
        // 无法还原这个名字，所以这两种格式继续不缓存。
        let uncacheable_archon_dll = agent_name == "archon"
            && matches!(format, OutputFormat::Dll | OutputFormat::ReflectiveDll);

        // 源码指纹参与缓存键：只改 agent 源码、不动版本号时键也必须变化，
        // 否则会命中上一次的产物，让回归测试测到旧包。源码树只有几 MB，
        // 每次请求遍历一次的代价远小于一次误判。
        let source_fp = source_fingerprint(source_root)?;
        tracing::debug!(
            agent = agent_name,
            fingerprint = %source_fp,
            "computed payload cache source fingerprint"
        );

        let cache_key = if uncacheable_archon_dll {
            None
        } else {
            Some(compute_cache_key(
                agent_name,
                architecture,
                format,
                &config_bytes,
                self.inner.binary_patch.as_ref(),
                &source_fp,
            )?)
        };

        if let Some(ref key) = cache_key
            && let Some(cached) = self.inner.cache.get(key).await
        {
            progress(BuildProgress {
                level: "Info".to_owned(),
                message: "cache hit — returning cached artifact".to_owned(),
            });
            let file_name =
                format!("{agent_name}{}{}", architecture.suffix(), format.file_extension());
            return Ok(PayloadArtifact {
                bytes: cached,
                file_name,
                format: request.format.clone(),
                // 能进缓存的只有非 Archon 产物和 Archon 的 EXE/Shellcode 类
                // 格式（DLL/反射 DLL 已在上方排除），它们都不需要导出名。
                export_name: None,
            });
        }

        progress(BuildProgress { level: "Info".to_owned(), message: "starting build".to_owned() });

        let temp_dir = TempDir::new()?;
        let agent_ctx = AgentBuildContext { name: agent_name, source_root };
        let (mut compiled, export_name) = self
            .build_impl(
                listener,
                architecture,
                format,
                &config,
                &agent_ctx,
                temp_dir.path(),
                ecdh_pub_key,
                &mut progress,
            )
            .await?;
        let file_name = format!("{agent_name}{}{}", architecture.suffix(), format.file_extension());

        let manifest = build_manifest(
            listener,
            agent_type,
            &request.arch,
            &request.format,
            &self.inner.default_demon,
            export_name.as_deref(),
        );
        append_manifest(&mut compiled, &manifest)?;

        if let Some(ref key) = cache_key {
            self.inner.cache.put(key, &compiled).await;
        }

        Ok(PayloadArtifact {
            bytes: compiled,
            file_name,
            format: request.format.clone(),
            export_name,
        })
    }

    /// Return a reference to the payload artifact cache.
    pub fn cache(&self) -> &PayloadCache {
        &self.inner.cache
    }

    #[doc(hidden)]
    pub fn disabled_for_tests() -> Self {
        Self::disabled_with_reason(None)
    }

    /// 构造函数链式启动失败时使用：保存真实原因，并让所有构建请求立即失败。
    ///
    /// 二进制入口与库是同一个 crate 的两个 target，因此该构造函数必须是
    /// `pub` 才能从 `main.rs` 调用；它不是给外部调用者的常规构建入口。
    #[doc(hidden)]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::disabled_with_reason(Some(reason.into()))
    }

    fn disabled_with_reason(unavailable_reason: Option<String>) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let unknown_version =
            ToolchainVersion { major: 0, minor: 0, patch: 0, raw: "0.0.0".to_owned() };
        Self {
            inner: Arc::new(PayloadBuilderInner {
                toolchain: Toolchain {
                    compiler_x64: PathBuf::from("/nonexistent/x64-gcc"),
                    compiler_x64_version: unknown_version.clone(),
                    compiler_x86: PathBuf::from("/nonexistent/x86-gcc"),
                    compiler_x86_version: unknown_version.clone(),
                    nasm: PathBuf::from("/nonexistent/nasm"),
                    nasm_version: unknown_version,
                },
                source_root: root.join("agent/demon"),
                archon_source_root: PathBuf::from("/nonexistent/agent/archon"),
                phantom_source_root: PathBuf::from("/nonexistent/agent/phantom"),
                specter_source_root: PathBuf::from("/nonexistent/agent/specter"),
                shellcode_x64_template: root.join("payloads/templates/Shellcode.x64.bin"),
                shellcode_x86_template: root.join("payloads/templates/Shellcode.x86.bin"),
                dllldr_x64_template: root.join("payloads/templates/DllLdr.x64.bin"),
                stager_template: root.join("payloads/templates/MainStager.c"),
                default_demon: DemonConfig {
                    sleep: None,
                    jitter: None,
                    indirect_syscall: false,
                    stack_duplication: false,
                    sleep_technique: None,
                    proxy_loading: None,
                    amsi_etw_patching: None,
                    injection: None,
                    dotnet_name_pipe: None,
                    binary: None,
                    init_secret: None,
                    init_secrets: Vec::new(),
                    trust_x_forwarded_for: false,
                    trusted_proxy_peers: Vec::new(),
                    heap_enc: true,
                    job_execution: JobExecutionMode::Thread,
                    stomp_dll: None,
                },
                unavailable_reason,
                binary_patch: None,
                cache: PayloadCache::new(PathBuf::from("/nonexistent/payload-cache")),
            }),
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn with_paths_for_tests(
        toolchain: Toolchain,
        source_root: PathBuf,
        archon_source_root: PathBuf,
        shellcode_x64_template: PathBuf,
        shellcode_x86_template: PathBuf,
        dllldr_x64_template: PathBuf,
        stager_template: PathBuf,
        default_demon: DemonConfig,
        binary_patch: Option<BinaryConfig>,
        cache_dir: PathBuf,
    ) -> Self {
        Self {
            inner: Arc::new(PayloadBuilderInner {
                toolchain,
                source_root,
                archon_source_root,
                phantom_source_root: PathBuf::from("/nonexistent/agent/phantom"),
                specter_source_root: PathBuf::from("/nonexistent/agent/specter"),
                shellcode_x64_template,
                shellcode_x86_template,
                dllldr_x64_template,
                stager_template,
                default_demon,
                unavailable_reason: None,
                binary_patch,
                cache: PayloadCache::new(cache_dir),
            }),
        }
    }
}

/// Build a [`PayloadManifest`] from the listener config and build parameters.
///
/// The manifest is appended to every compiled payload so that
/// `red-cell-cli payload inspect` can extract build metadata offline.
fn build_manifest(
    listener: &ListenerConfig,
    agent_type: &str,
    arch: &str,
    format: &str,
    demon: &DemonConfig,
    export_name: Option<&str>,
) -> PayloadManifest {
    let ListenerConfig::Http(http) = listener;
    let (hosts, port, secure, kill_date_str, working_hours_str) = (
        http.hosts.clone(),
        Some(http.port_conn.unwrap_or(http.port_bind)),
        http.secure,
        http.kill_date.clone(),
        http.working_hours.clone(),
    );

    // 清单里的回调地址必须和真正编译进 agent 的地址一致，
    // 否则 `payload inspect` 会显示根路径、实际却回调到 URI 路径。
    // 复用 Rust agent 的构造逻辑，避免两处规则漂移。
    let callback_url = Some(rust_agent::url::rust_agent_callback_url(listener));

    let init_secret_hash = if !demon.init_secrets.is_empty() {
        demon
            .init_secrets
            .iter()
            .max_by_key(|v| v.version)
            .map(|entry| hash_init_secret(&entry.secret))
    } else {
        demon.init_secret.as_deref().map(|s| hash_init_secret(s))
    };

    let sleep_ms = demon.sleep.map(|s| s.saturating_mul(1000));
    let jitter = demon.jitter.map(u32::from);

    let kill_date_epoch = config_values::parse_kill_date(kill_date_str.as_deref()).unwrap_or(0);
    let kill_date = if kill_date_epoch > 0 { kill_date_str } else { None };

    let working_hours_packed =
        config_values::parse_working_hours(working_hours_str.as_deref()).unwrap_or(0);
    let working_hours_mask =
        if working_hours_packed != 0 { Some(working_hours_packed as u32) } else { None };

    let built_at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".to_owned());

    PayloadManifest {
        agent_type: agent_type.to_owned(),
        arch: arch.to_owned(),
        format: format.to_owned(),
        hosts,
        port,
        secure,
        callback_url,
        sleep_ms,
        jitter,
        init_secret_hash,
        kill_date,
        working_hours_mask,
        listener_name: listener.name().to_owned(),
        export_name: export_name.map(str::to_owned),
        built_at,
    }
}

/// Append a build manifest to payload bytes.
fn append_manifest(
    bytes: &mut Vec<u8>,
    manifest: &PayloadManifest,
) -> Result<(), PayloadBuildError> {
    let trailer = encode_manifest(manifest).map_err(|e| {
        PayloadBuildError::Io(std::io::Error::other(format!("manifest encode: {e}")))
    })?;
    bytes.extend_from_slice(&trailer);
    Ok(())
}

/// 环境变量：显式指定仓库根（内含 `agent/` 源码树的目录）。
///
/// 部署形态下二进制与源码常常不在同一路径，编译期常量只在“原地编译、原地运行”
/// 时可用的兜底，运维应当用它把仓库根钉死。
pub(crate) const ENV_REPO_ROOT: &str = "RED_CELL_REPO_ROOT";

/// 判定目录是否是仓库根的唯一标记：`agent/` 源码目录存在。
const REPO_ROOT_MARKER_DIR: &str = "agent";

/// 仓库根的来源，用于启动日志与错误定位（不同来源对应不同的排查方向）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepoRootSource {
    /// 环境变量 `RED_CELL_REPO_ROOT` 指定。
    EnvOverride,
    /// 从当前可执行文件所在目录逐级向上探测到。
    ExeAncestor,
    /// 回退到编译期 `CARGO_MANIFEST_DIR` 的父目录（原地编译原地运行时才有效）。
    CompileTime,
}

impl RepoRootSource {
    /// 日志与错误消息中展示的来源标识。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env:RED_CELL_REPO_ROOT",
            Self::ExeAncestor => "exe-ancestor",
            Self::CompileTime => "compile-time",
        }
    }
}

/// 解析仓库根：环境变量 > 可执行文件向上探测 > 编译期常量。
///
/// 编译期常量把构建机的绝对路径烧进二进制，换部署目录后载荷构建会报
/// “找不到仓库根”，而 teamserver 其余功能正常，极难定位。改为运行时解析后，
/// 部署时只需设置 `RED_CELL_REPO_ROOT`，或把源码树放在可执行文件的上层目录。
pub(crate) fn workspace_root() -> Result<PathBuf, PayloadBuildError> {
    let env_override = std::env::var(ENV_REPO_ROOT).ok();
    let current_exe = std::env::current_exe().ok();
    let compile_time_manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (root, source) = resolve_workspace_root(
        env_override.as_deref(),
        current_exe.as_deref(),
        compile_time_manifest_dir,
    )?;
    tracing::info!(
        repo_root = %root.display(),
        source = source.as_str(),
        "payload builder repository root resolved"
    );
    Ok(root)
}

/// [`workspace_root`] 的纯函数形态：不读环境、不碰进程状态，便于单测三种优先级。
pub(crate) fn resolve_workspace_root(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    compile_time_manifest_dir: &Path,
) -> Result<(PathBuf, RepoRootSource), PayloadBuildError> {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = Path::new(trimmed);
            if !candidate.join(REPO_ROOT_MARKER_DIR).is_dir() {
                return Err(PayloadBuildError::ToolchainUnavailable {
                    message: format!(
                        "failed to resolve repository root: `{}` set to `{}` but `{}/{}` does not exist",
                        ENV_REPO_ROOT,
                        candidate.display(),
                        candidate.display(),
                        REPO_ROOT_MARKER_DIR
                    ),
                });
            }
            return canonicalize_repo_root(candidate, RepoRootSource::EnvOverride);
        }
    }

    if let Some(exe) = current_exe {
        // skip(1)：从可执行文件所在目录开始，而不是可执行文件本身。
        for ancestor in exe.ancestors().skip(1) {
            if ancestor.join(REPO_ROOT_MARKER_DIR).is_dir() {
                return canonicalize_repo_root(ancestor, RepoRootSource::ExeAncestor);
            }
        }
    }

    let compile_time_root = compile_time_manifest_dir.parent().ok_or_else(|| {
        PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "failed to resolve repository root: manifest directory `{}` has no parent",
                compile_time_manifest_dir.display()
            ),
        }
    })?;
    canonicalize_repo_root(compile_time_root, RepoRootSource::CompileTime)
}

/// 规范化仓库根路径并保留来源标记。
fn canonicalize_repo_root(
    candidate: &Path,
    source: RepoRootSource,
) -> Result<(PathBuf, RepoRootSource), PayloadBuildError> {
    // 同 toolchain::canonicalize_no_verbatim：剥掉 `\\?\` 前缀，
    // 避免以 verbatim 路径启动 gcc 时找不到内部 cc1。
    toolchain::canonicalize_no_verbatim(candidate).map(|path| (path, source)).map_err(|error| {
        PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "failed to resolve repository root from {}: {error} (path `{}`)",
                source.as_str(),
                candidate.display()
            ),
        }
    })
}

#[cfg(test)]
mod tests;
