//! Toolchain discovery and version verification for cross-compilation.
//!
//! Resolves MinGW-w64 (GCC) and NASM executables from the PATH or
//! well-known install locations and verifies that their versions meet
//! the minimum requirements for Archon payload compilation.

use std::path::{Path, PathBuf};

use super::PayloadBuildError;

/// Parsed semantic version reported by a toolchain binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolchainVersion {
    /// Major version component.
    pub major: u32,
    /// Minor version component.
    pub minor: u32,
    /// Patch version component.
    pub patch: u32,
    /// Raw version string as extracted from the tool's output.
    pub raw: String,
}

impl std::fmt::Display for ToolchainVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.raw)
    }
}

/// Minimum version requirement (major.minor) for a toolchain binary.
pub(super) struct VersionRequirement {
    pub(super) major: u32,
    pub(super) minor: u32,
}

impl VersionRequirement {
    pub(super) fn is_satisfied_by(&self, version: &ToolchainVersion) -> bool {
        (version.major, version.minor) >= (self.major, self.minor)
    }
}

/// Minimum GCC version required for MinGW cross-compilation (10.0+).
pub(super) const GCC_MIN_VERSION: VersionRequirement = VersionRequirement { major: 10, minor: 0 };

/// Minimum NASM version required for Win32/Win64 object output (2.14+).
pub(super) const NASM_MIN_VERSION: VersionRequirement = VersionRequirement { major: 2, minor: 14 };

#[derive(Clone, Debug)]
pub(super) struct Toolchain {
    pub(super) compiler_x64: PathBuf,
    // Version fields are used by the tracing log at startup and in tests; the
    // dead_code lint does not track macro-argument usage.
    #[allow(dead_code)]
    pub(super) compiler_x64_version: ToolchainVersion,
    pub(super) compiler_x86: PathBuf,
    #[allow(dead_code)]
    pub(super) compiler_x86_version: ToolchainVersion,
    pub(super) nasm: PathBuf,
    #[allow(dead_code)]
    pub(super) nasm_version: ToolchainVersion,
}

/// Resolve an executable path from an optional configured value or a fallback
/// program name looked up via PATH and well-known locations.
pub(super) fn resolve_executable(
    configured: Option<&str>,
    fallback_name: &str,
    repo_root: Option<&Path>,
) -> Result<PathBuf, PayloadBuildError> {
    let candidate = configured
        .map(|path| {
            let path = PathBuf::from(path);
            if path.is_relative() {
                repo_root.map_or(path.clone(), |repo_root| repo_root.join(path))
            } else {
                path
            }
        })
        .or_else(|| find_in_path_or_common_locations(fallback_name))
        .ok_or_else(|| PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "required executable `{fallback_name}` was not found in PATH or common \
                 toolchain locations (/usr/bin, /usr/local/bin, /opt/mingw)"
            ),
        })?;

    if candidate.is_file() {
        canonicalize_no_verbatim(candidate.as_path()).map_err(|source| {
            PayloadBuildError::ToolchainUnavailable {
                message: format!("failed to resolve {}: {source}", candidate.display()),
            }
        })
    } else {
        Err(PayloadBuildError::ToolchainUnavailable {
            message: format!("executable does not exist: {}", candidate.display()),
        })
    }
}

/// `std::fs::canonicalize` returns verbatim (`\\?\`) paths on Windows. GCC
/// derives its install prefix from `argv[0]` and cannot resolve its internal
/// `cc1` executable when launched through a verbatim path, so strip the
/// prefix and keep the plain Win32 form.
pub(super) fn canonicalize_no_verbatim(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(|resolved| {
        let text = resolved.as_os_str().to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{rest}"))
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            PathBuf::from(rest.to_owned())
        } else {
            resolved
        }
    })
}

/// 生成某个工具名在文件系统上的候选文件名。
///
/// Windows 的可执行文件带 `.exe` 扩展名，而调用方（profile、测试、用户）
/// 通常只传不带扩展的工具名（如 `x86_64-w64-mingw32-gcc`）。若不做这一步补全，
/// `SMARTLINK_MINGW_BIN` 与 MSYS2 默认目录这两条兜底路径会永远匹配不到文件，
/// 表现为「装了 MinGW 却报 toolchain unavailable」。
fn executable_names(program: &str) -> Vec<String> {
    // Windows 上需要追加 `.exe` 候选名，因此声明 mut；其余平台名单固定。
    #[cfg(windows)]
    let mut names = vec![program.to_owned()];
    #[cfg(not(windows))]
    let names = vec![program.to_owned()];
    #[cfg(windows)]
    if !program.to_ascii_lowercase().ends_with(".exe") {
        names.push(format!("{program}.exe"));
    }
    names
}

/// 在给定目录集合里按候选文件名查找可执行文件。
///
/// 抽成纯函数是为了让单元测试能用临时目录验证「目录里有 `xxx.exe`、
/// 调用方只传 `xxx`」这种 Windows 特有场景，而不必改动进程级环境变量。
fn find_in_dirs(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let names = executable_names(program);
    dirs.iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// 在 PATH 里按候选文件名查找可执行文件。
fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    find_in_dirs(program, &dirs)
}

/// 环境变量名：显式指定 MinGW 工具链所在目录（`gcc` 与 `nasm` 同时可用的 bin 目录）。
///
/// Windows 上 MinGW 通常不在 PATH 里（如 winlibs 解压即用），该变量让运维
/// 不用改系统 PATH 就能让 teamserver 找到工具链；多个目录用 `;`/`:` 分隔。
pub(super) const MINGW_BIN_ENV: &str = "SMARTLINK_MINGW_BIN";

/// 除 PATH 外还要搜索的工具链目录。
///
/// POSIX 侧沿用发行版常见安装位置；Windows 侧覆盖 MSYS2 的默认布局，
/// 以及 winlibs 便携包在本机的解压位置（README 记录的标准路径）。
fn extra_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(raw) = std::env::var_os(MINGW_BIN_ENV) {
        dirs.extend(std::env::split_paths(&raw));
    }
    #[cfg(windows)]
    const PLATFORM_DIRS: &[&str] = &[
        r"C:\msys64\mingw64\bin",
        r"C:\msys64\ucrt64\bin",
        r"C:\msys64\mingw32\bin",
        r"C:\mingw64\bin",
        r"C:\mingw32\bin",
        r"D:\tools\winlibs\mingw64\bin",
        r"D:\tools\winlibs\mingw32\bin",
    ];
    #[cfg(not(windows))]
    const PLATFORM_DIRS: &[&str] = &[
        "/usr/bin",
        "/usr/local/bin",
        "/opt/mingw/bin",
        "/opt/mingw64/bin",
        "/usr/x86_64-w64-mingw32/bin",
        "/usr/i686-w64-mingw32/bin",
    ];
    dirs.extend(PLATFORM_DIRS.iter().map(PathBuf::from));
    dirs
}

/// Search PATH then well-known toolchain install locations for `program`.
///
/// 顺序：PATH（或调用方给的绝对路径）→ `SMARTLINK_MINGW_BIN` → 平台常见目录。
pub(super) fn find_in_path_or_common_locations(program: &str) -> Option<PathBuf> {
    if let Some(found) = find_in_path(program) {
        return Some(found);
    }
    // 兜底目录同样要按平台补全扩展名，否则 Windows 上只能命中 PATH，
    // MSYS2 / SMARTLINK_MINGW_BIN 这两条兜底路径的命中率是 0。
    let dirs = extra_search_dirs();
    find_in_dirs(program, &dirs)
}

/// Parse `major.minor.patch` triples from a version token.
///
/// 除标准的 `12.2.0` / `10` / `2.16` 外，还接受 Debian/Ubuntu 打包 GCC 的
/// `<major>-<abi>` 形式（如 `14-win32`、`14-posix`）：主版本号后可跟任意
/// 非数字尾巴，只取开头连续的数字作为 major，其余按缺失补 0。
/// 尾巴不得改变已解析出的版本语义，`9-win32` 仍是 9。
fn parse_version_triple(token: &str) -> Option<(u32, u32, u32)> {
    // 按 '.' 拆出主版本片段，再从该片段开头截取连续数字，
    // 这样 "14-win32" 取到 "14"，"12.2.0" 仍按原路径拆成 12/2/0。
    let mut parts = token.splitn(3, '.');
    let major_token = parts.next()?;
    let major_digits: String = major_token.chars().take_while(|c| c.is_ascii_digit()).collect();
    let major = major_digits.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// 判断一个空白分隔的 token 是否是"以数字开头"的候选版本号。
///
/// 只要求首字符是 ASCII 数字，不再要求含点号：Debian 的 MinGW 输出
/// `... (GCC) 14-win32`，版本 token 没有点，但确实是版本号。
fn looks_like_version_token(token: &str) -> bool {
    token.chars().next().is_some_and(|c| c.is_ascii_digit())
}

/// Extract a version from GCC `--version` output.
///
/// GCC emits a first line like:
/// `x86_64-w64-mingw32-gcc (GCC) 12.2.0 20220819 (Release)`
///
/// Debian/Ubuntu 打包的 mingw-w64 输出形如：
/// `x86_64-w64-mingw32-gcc-14-win32 (GCC) 14-win32`
/// （版本号带 ABI 后缀、无点号），同样按候选版本 token 处理。
pub(super) fn parse_gcc_version(
    output: &str,
    path: &Path,
) -> Result<ToolchainVersion, PayloadBuildError> {
    let first_line = output.lines().next().unwrap_or("").trim();
    let token =
        first_line.split_whitespace().find(|t| looks_like_version_token(t)).ok_or_else(|| {
            PayloadBuildError::ToolchainUnavailable {
                message: format!(
                    "could not parse version from `{} --version` output: {:?}",
                    path.display(),
                    first_line
                ),
            }
        })?;
    let (major, minor, patch) =
        parse_version_triple(token).ok_or_else(|| PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "invalid version string `{token}` from `{} --version`",
                path.display()
            ),
        })?;
    Ok(ToolchainVersion { major, minor, patch, raw: token.to_owned() })
}

/// Extract a version from NASM `--version` output.
///
/// NASM emits a first line like: `NASM version 2.16.01 compiled on ...`
pub(super) fn parse_nasm_version(
    output: &str,
    path: &Path,
) -> Result<ToolchainVersion, PayloadBuildError> {
    let first_line = output.lines().next().unwrap_or("").trim();
    let token =
        first_line.split_whitespace().find(|t| looks_like_version_token(t)).ok_or_else(|| {
            PayloadBuildError::ToolchainUnavailable {
                message: format!(
                    "could not parse version from `{} --version` output: {:?}",
                    path.display(),
                    first_line
                ),
            }
        })?;
    let (major, minor, patch) =
        parse_version_triple(token).ok_or_else(|| PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "invalid version string `{token}` from `{} --version`",
                path.display()
            ),
        })?;
    Ok(ToolchainVersion { major, minor, patch, raw: token.to_owned() })
}

/// Obtain `--version` output by spawning the tool binary.
pub(super) fn run_version_command(path: &Path) -> Result<String, PayloadBuildError> {
    let output = std::process::Command::new(path).arg("--version").output().map_err(|err| {
        PayloadBuildError::ToolchainUnavailable {
            message: format!("failed to run `{} --version`: {err}", path.display()),
        }
    })?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run `path --version` (or obtain the version string via `output_fn`),
/// parse with `parse_fn`, and enforce `requirement`.
pub(super) fn verify_tool_version_with(
    path: &Path,
    parse_fn: fn(&str, &Path) -> Result<ToolchainVersion, PayloadBuildError>,
    requirement: &VersionRequirement,
    output_fn: fn(&Path) -> Result<String, PayloadBuildError>,
) -> Result<ToolchainVersion, PayloadBuildError> {
    let stdout = output_fn(path)?;
    let version = parse_fn(&stdout, path)?;
    if requirement.is_satisfied_by(&version) {
        Ok(version)
    } else {
        Err(PayloadBuildError::ToolchainUnavailable {
            message: format!(
                "`{}` version {} is below the minimum required {}.{}",
                path.display(),
                version,
                requirement.major,
                requirement.minor,
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 平台常见目录必须覆盖实际安装布局，否则「装了 MinGW 但不在 PATH」
    /// 时载荷构建会误报找不到工具链。
    #[test]
    fn extra_search_dirs_include_platform_layouts() {
        let dirs = extra_search_dirs();
        assert!(!dirs.is_empty(), "搜索目录列表不能为空");
        #[cfg(windows)]
        assert!(
            dirs.iter().any(|dir| dir.to_string_lossy().ends_with(r"msys64\mingw64\bin")),
            "Windows 搜索目录应包含 MSYS2 默认 MinGW 位置: {dirs:?}"
        );
        #[cfg(not(windows))]
        assert!(
            dirs.iter().any(|dir| dir.as_path() == Path::new("/usr/bin")),
            "POSIX 搜索目录应包含 /usr/bin: {dirs:?}"
        );
    }
    #[test]
    fn parse_gcc_version_extracts_version_triple() -> Result<(), Box<dyn std::error::Error>> {
        let output = "x86_64-w64-mingw32-gcc (GCC) 12.2.0 20220819 (Release)\n";
        let path = Path::new("/usr/bin/x86_64-w64-mingw32-gcc");
        let ver = parse_gcc_version(output, path)?;
        assert_eq!(
            ver,
            ToolchainVersion { major: 12, minor: 2, patch: 0, raw: "12.2.0".to_owned() }
        );
        Ok(())
    }

    /// Debian/Ubuntu 打包的 MinGW-w64 把版本号与 ABI 后缀写在一起，
    /// 形如 `x86_64-w64-mingw32-gcc (GCC) 14-win32`，没有点号。
    /// 部署机（Debian 13）实测两种 alternative（posix/win32）都是这个格式，
    /// 老代码只认含点号的 token，导致整个 payload 构建被判定为工具链不可用。
    #[test]
    fn parse_gcc_version_accepts_debian_abi_suffix() -> Result<(), Box<dyn std::error::Error>> {
        let output = "x86_64-w64-mingw32-gcc-14-win32 (GCC) 14-win32\n\
                      Copyright (C) 2024 Free Software Foundation, Inc.\n";
        let path = Path::new("/usr/bin/x86_64-w64-mingw32-gcc-14-win32");
        let ver = parse_gcc_version(output, path)?;
        assert_eq!(
            ver,
            ToolchainVersion { major: 14, minor: 0, patch: 0, raw: "14-win32".to_owned() }
        );
        // 14.0 满足最低 10.0 要求
        assert!(GCC_MIN_VERSION.is_satisfied_by(&ver));
        Ok(())
    }

    /// 同样带 `-posix` 后缀的 alternative 也必须能解析。
    #[test]
    fn parse_gcc_version_accepts_debian_posix_suffix() -> Result<(), Box<dyn std::error::Error>> {
        let output = "i686-w64-mingw32-gcc-14-posix (GCC) 14-posix\n";
        let path = Path::new("/usr/bin/i686-w64-mingw32-gcc-14-posix");
        let ver = parse_gcc_version(output, path)?;
        assert_eq!(
            ver,
            ToolchainVersion { major: 14, minor: 0, patch: 0, raw: "14-posix".to_owned() }
        );
        Ok(())
    }

    #[test]
    fn parse_nasm_version_extracts_version_triple() -> Result<(), Box<dyn std::error::Error>> {
        let output = "NASM version 2.16.01 compiled on Jan  1 2023\n";
        let path = Path::new("/usr/bin/nasm");
        let ver = parse_nasm_version(output, path)?;
        assert_eq!(
            ver,
            ToolchainVersion { major: 2, minor: 16, patch: 1, raw: "2.16.01".to_owned() }
        );
        Ok(())
    }

    #[test]
    fn parse_gcc_version_rejects_unparseable_output() {
        let path = Path::new("/usr/bin/gcc");
        let err = parse_gcc_version("not a version string", path)
            .expect_err("unparseable output should be rejected");
        assert!(matches!(err, PayloadBuildError::ToolchainUnavailable { .. }));
    }

    /// 纯字母/符号 token 仍须拒绝，不能因为放宽规则就误收。
    #[test]
    fn parse_gcc_version_rejects_alpha_only_token() {
        let path = Path::new("/usr/bin/gcc");
        let err = parse_gcc_version("gcc (GCC) unknown-release\n", path)
            .expect_err("non-numeric version token should be rejected");
        assert!(matches!(err, PayloadBuildError::ToolchainUnavailable { .. }));
    }

    #[test]
    fn find_in_path_or_common_locations_returns_none_for_missing_program() {
        // A program with this name cannot plausibly exist anywhere.
        let found = find_in_path_or_common_locations("__red_cell_nonexistent_tool_zzz__");
        assert_eq!(found, None);
    }

    #[test]
    fn find_in_path_or_common_locations_finds_path_program() {
        // 确认 PATH 搜索在不改动全局环境的情况下工作。POSIX 用 /bin/sh，
        // Windows 用系统自带的 cmd.exe——两者都保证存在于 PATH。
        #[cfg(windows)]
        let found = find_in_path_or_common_locations("cmd");
        #[cfg(not(windows))]
        let found = find_in_path_or_common_locations("sh");
        assert!(found.is_some(), "PATH lookup should find the platform shell");
    }

    /// Windows 上工具名不带 `.exe`，兜底目录搜索必须自动补扩展名。
    ///
    /// 回归背景：本机装了 MSYS2 且已设置 `SMARTLINK_MINGW_BIN`，teamserver 仍报
    /// `required executable ... was not found`；根因是兜底目录分支直接 join 裸工具名。
    #[test]
    fn find_in_dirs_completes_windows_executable_extension() {
        let dir =
            std::env::temp_dir().join(format!("red-cell-toolchain-fixture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        // Windows 夹具带 `.exe`，POSIX 夹具不带扩展名，模拟两侧真实布局。
        let file_name = if cfg!(windows) { "fake-tool.exe" } else { "fake-tool" };
        let tool = dir.join(file_name);
        std::fs::write(&tool, b"").expect("write placeholder");
        // 调用方只传工具名（与 profile / resolve_executable 的入参一致）。
        let found = find_in_dirs("fake-tool", std::slice::from_ref(&dir));
        assert_eq!(found.as_deref(), Some(tool.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 已带 `.exe` 的名字不能重复补后缀，否则候选列表会多出 `xxx.exe.exe`。
    #[cfg(windows)]
    #[test]
    fn executable_names_adds_exe_suffix_once() {
        assert_eq!(executable_names("nasm"), vec!["nasm".to_owned(), "nasm.exe".to_owned()]);
        assert_eq!(executable_names("nasm.exe"), vec!["nasm.exe".to_owned()]);
    }

    #[test]
    fn parse_version_triple_full() {
        assert_eq!(parse_version_triple("12.2.0"), Some((12, 2, 0)));
    }

    #[test]
    fn parse_version_triple_major_only() {
        assert_eq!(parse_version_triple("10"), Some((10, 0, 0)));
    }

    #[test]
    fn parse_version_triple_major_minor_only() {
        assert_eq!(parse_version_triple("2.16"), Some((2, 16, 0)));
    }

    /// Debian 的 `14-win32`：主版本号后可跟任意非数字尾巴，只取数字部分。
    #[test]
    fn parse_version_triple_accepts_debian_abi_suffix() {
        assert_eq!(parse_version_triple("14-win32"), Some((14, 0, 0)));
        assert_eq!(parse_version_triple("14-posix"), Some((14, 0, 0)));
    }

    #[test]
    fn parse_version_triple_rejects_empty() {
        assert_eq!(parse_version_triple(""), None);
    }

    #[test]
    fn parse_version_triple_rejects_non_numeric() {
        assert_eq!(parse_version_triple("abc"), None);
    }

    /// 尾缀不得覆盖主版本号语义：`9-win32` 仍是 9，不能因尾缀判成新版。
    #[test]
    fn parse_version_triple_suffix_keeps_major() {
        assert_eq!(parse_version_triple("9-win32"), Some((9, 0, 0)));
    }

    #[test]
    fn version_requirement_satisfied_by_exact_match() {
        let req = VersionRequirement { major: 10, minor: 0 };
        let ver = ToolchainVersion { major: 10, minor: 0, patch: 0, raw: "10.0.0".to_owned() };
        assert!(req.is_satisfied_by(&ver));
    }

    #[test]
    fn version_requirement_satisfied_by_higher_version() {
        let req = VersionRequirement { major: 10, minor: 0 };
        let ver = ToolchainVersion { major: 12, minor: 2, patch: 0, raw: "12.2.0".to_owned() };
        assert!(req.is_satisfied_by(&ver));
    }

    #[test]
    fn version_requirement_not_satisfied_by_lower_version() {
        let req = VersionRequirement { major: 10, minor: 0 };
        let ver = ToolchainVersion { major: 9, minor: 99, patch: 0, raw: "9.99.0".to_owned() };
        assert!(!req.is_satisfied_by(&ver));
    }

    /// 回归：Debian 格式的 14-win32 必须被识别为满足最低 10.0，
    /// 这正是部署机上 payload 构建被误禁用的原因。
    #[test]
    fn version_requirement_accepts_debian_style_version() {
        let ver = ToolchainVersion { major: 14, minor: 0, patch: 0, raw: "14-win32".to_owned() };
        assert!(GCC_MIN_VERSION.is_satisfied_by(&ver));
    }
}
