//! Compiler invocation, diagnostic parsing, and source file discovery.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use red_cell_common::operator::CompilerDiagnostic;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::formats::Architecture;
use super::{BuildProgress, MAX_STDERR_TAIL_LINES, PayloadBuildError};

/// 子进程输出通道容量：有界背压，避免编译器刷屏时无界占用内存。
const COMPILER_OUTPUT_CHANNEL_CAPACITY: usize = 256;

/// 诊断收集阶段最多保留的 stderr 行数上限（超出后仍继续排空管道，避免子进程阻塞）。
const MAX_COLLECTED_STDERR_LINES: usize = 512;

/// Tag identifying which stream a line originated from.
enum StreamTag {
    Stdout,
    Stderr,
}

/// 构造编译器子进程，并把工具自身所在目录前置到子进程的 `PATH`。
///
/// 为什么需要这一步：Windows 上 `x86_64-w64-mingw32-gcc.exe` 只是驱动，
/// 真正编译的是 `lib/gcc/<triple>/<ver>/cc1.exe`，链接时还会拉起同目录的
/// `as.exe` / `ld.exe`。这些后端进程依赖 `mingw64/bin` 下的运行库 DLL
/// （libgmp-10.dll、libmpc-*.dll、libisl-*.dll、libzstd.dll 等）。若启动
/// teamserver 的 shell 没有把工具目录写进 `PATH`，后端进程在加载阶段就以
/// `STATUS_DLL_NOT_FOUND`（0xC0000135）秒退，驱动侧只看到 exit code 1 且
/// stderr 为空——即典型的「静默编译失败」。显式前置工具目录即可覆盖该场景，
/// 且不影响 Linux（那里工具目录本身就在 PATH 中，前置只是多一条同值项）。
fn command_with_toolchain_env(program: &Path) -> Command {
    let mut command = Command::new(program);
    if let Some(path) = toolchain_search_path(program) {
        command.env("PATH", path);
    }
    command
}

/// 计算子进程应使用的 `PATH`：工具目录在前，当前进程的 `PATH` 在后。
///
/// 拆成独立函数是为了能直接对结果做断言——`tokio::process::Command`
/// 不暴露读取已设置环境变量的接口。
fn toolchain_search_path(program: &Path) -> Option<OsString> {
    // 目录名为空说明调用方传的是裸工具名，交给系统 PATH 搜索即可。
    let dir = program.parent().filter(|dir| !dir.as_os_str().is_empty())?;
    let mut search_paths = Vec::with_capacity(2);
    search_paths.push(dir.to_path_buf());
    if let Some(existing) = std::env::var_os("PATH") {
        search_paths.extend(std::env::split_paths(&existing));
    }
    // join_paths 只在路径里出现平台分隔符时才失败，失败就保持继承的 PATH。
    std::env::join_paths(search_paths).ok()
}

/// Spawn a compiler command, stream its output via `progress`, and collect
/// stderr for diagnostic parsing on failure.
pub(super) async fn run_command<F>(
    program: &Path,
    args: &[OsString],
    cwd: &Path,
    progress: &mut F,
) -> Result<(), PayloadBuildError>
where
    F: FnMut(BuildProgress),
{
    let command_line = std::iter::once(program.display().to_string())
        .chain(args.iter().map(|arg| arg.to_string_lossy().into_owned()))
        .collect::<Vec<_>>()
        .join(" ");
    progress(BuildProgress { level: "Info".to_owned(), message: command_line.clone() });

    let mut command = command_with_toolchain_env(program);
    command.args(args).current_dir(cwd).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| PayloadBuildError::Io(std::io::Error::other("missing child stdout")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| PayloadBuildError::Io(std::io::Error::other("missing child stderr")))?;

    // 使用有界通道对子进程输出施加背压，避免编译器模板报错刷屏时无界占用内存。
    let (sender, mut receiver) =
        mpsc::channel::<(StreamTag, String)>(COMPILER_OUTPUT_CHANNEL_CAPACITY);
    let stdout_sender = sender.clone();
    let stderr_sender = sender;

    let stdout_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await? {
            if stdout_sender.send((StreamTag::Stdout, line)).await.is_err() {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    });
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Some(line) = lines.next_line().await? {
            if stderr_sender.send((StreamTag::Stderr, line)).await.is_err() {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    });

    let mut stderr_lines: Vec<String> = Vec::new();
    while let Some((tag, line)) = receiver.recv().await {
        if line.trim().is_empty() {
            continue;
        }
        match tag {
            StreamTag::Stdout => {
                progress(BuildProgress { level: "Info".to_owned(), message: line });
            }
            StreamTag::Stderr => {
                if stderr_lines.len() < MAX_COLLECTED_STDERR_LINES {
                    stderr_lines.push(line.clone());
                }
                // Forward stderr as a warning so the operator sees it in real time.
                progress(BuildProgress { level: "Warning".to_owned(), message: line });
            }
        }
    }

    let status = child.wait().await?;
    stdout_task.await.map_err(|source| PayloadBuildError::Io(std::io::Error::other(source)))??;
    stderr_task.await.map_err(|source| PayloadBuildError::Io(std::io::Error::other(source)))??;

    if status.success() {
        Ok(())
    } else {
        // 空 stderr + 立即失败说明问题不在源码，而在后端进程没起来：
        // Windows 上最常见的是运行库 DLL 缺失或 PATH 未包含工具目录。
        // 补一条带退出码的提示，避免操作者只看到一句无迹可循的 command failed。
        let stderr_lines = if stderr_lines.is_empty() {
            vec![format!(
                "note: compiler {status} and produced no output; on Windows this usually means a missing runtime DLL or a PATH that omits the toolchain directory"
            )]
        } else {
            stderr_lines
        };
        let diagnostics =
            stderr_lines.iter().filter_map(|l| parse_compiler_diagnostic(l)).collect();
        let stderr_tail: Vec<String> =
            stderr_lines.into_iter().take(MAX_STDERR_TAIL_LINES).collect();
        Err(PayloadBuildError::CommandFailed { command: command_line, diagnostics, stderr_tail })
    }
}

/// Try to parse a single line of GCC or NASM compiler output as a structured diagnostic.
///
/// Handles the common format used by both compilers on Linux:
/// - `filename:line:col: severity: message`
/// - `filename:line: severity: message`
///
/// The optional flag that GCC appends at the end of warnings (`[-Wfoo]`) is
/// extracted as `error_code` when present.
pub fn parse_compiler_diagnostic(line: &str) -> Option<CompilerDiagnostic> {
    let line = line.trim_start();

    // Find the first colon that terminates the filename. On Linux, source paths
    // do not contain colons, so the first colon reliably marks the boundary.
    let first_colon = line.find(':')?;
    let filename = &line[..first_colon];
    if filename.is_empty() {
        return None;
    }

    // After the first colon: line-number[:col]: severity: message
    let after_filename = &line[first_colon + 1..];
    let second_colon = after_filename.find(':')?;
    let line_num: u32 = after_filename[..second_colon].trim().parse().ok()?;

    // What follows the line number colon may be either a column number or the severity.
    let after_line = &after_filename[second_colon + 1..];
    let (column, severity_text) = {
        if let Some(next_colon) = after_line.find(':') {
            let candidate = after_line[..next_colon].trim();
            if let Ok(col) = candidate.parse::<u32>() {
                (Some(col), after_line[next_colon + 1..].trim_start())
            } else {
                (None, after_line.trim_start())
            }
        } else {
            (None, after_line.trim_start())
        }
    };

    // Severity is one of the known GCC/NASM severity labels.
    const SEVERITIES: &[&str] = &["fatal error", "error", "warning", "note"];
    let (severity, rest_after_severity) = SEVERITIES
        .iter()
        .find_map(|&sev| severity_text.strip_prefix(sev).map(|rest| (sev, rest)))?;

    // After the severity there must be a `: message`.
    let message_raw = rest_after_severity.trim_start().strip_prefix(':')?.trim();
    if message_raw.is_empty() {
        return None;
    }

    // GCC appends the triggering flag in brackets at the end of warnings, e.g.
    // `unused variable 'x' [-Wunused-variable]`.  Extract it as error_code.
    let (message, error_code) = extract_gcc_flag(message_raw);

    Some(CompilerDiagnostic {
        filename: filename.to_owned(),
        line: line_num,
        column,
        severity: severity.to_owned(),
        error_code,
        message,
    })
}

/// Extract a trailing GCC diagnostic flag from a message, if present.
///
/// GCC appends flags in the form `[-Wfoo]` or `[-Werror=foo]` at the end of
/// warning/error messages.  Returns `(message_without_flag, Some(flag))` when
/// the pattern is matched, or `(message, None)` otherwise.
fn extract_gcc_flag(message: &str) -> (String, Option<String>) {
    let trimmed = message.trim();
    if trimmed.ends_with(']')
        && let Some(bracket_start) = trimmed.rfind('[')
    {
        let flag = &trimmed[bracket_start + 1..trimmed.len() - 1];
        if flag.starts_with('-') {
            let msg = trimmed[..bracket_start].trim().to_owned();
            return (msg, Some(flag.to_owned()));
        }
    }
    (trimmed.to_owned(), None)
}

/// Collect all `.c` source files from the standard Archon agent directories.
pub(super) fn c_sources(source_root: &Path) -> Result<Vec<PathBuf>, PayloadBuildError> {
    let mut sources = Vec::new();
    for dir in ["src/core", "src/crypt", "src/inject", "src/asm"] {
        let mut entries = std::fs::read_dir(source_root.join(dir))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("c"))
            .collect::<Vec<_>>();
        entries.sort();
        sources.extend(entries);
    }
    Ok(sources)
}

/// Collect architecture-specific `.asm` source files from the Archon agent tree.
pub(super) fn asm_sources(
    source_root: &Path,
    architecture: Architecture,
) -> Result<Vec<PathBuf>, PayloadBuildError> {
    let suffix = match architecture {
        Architecture::X64 => ".x64.asm",
        Architecture::X86 => ".x86.asm",
    };
    let mut entries = std::fs::read_dir(source_root.join("src/asm"))?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|name| name.contains(suffix))
        })
        .collect::<Vec<_>>();
    entries.sort();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：子进程 PATH 的首项必须是工具自身目录。
    ///
    /// 背景：MSYS2 GCC 16 的 `cc1.exe` 位于 `lib/gcc/...`，自身目录没有运行库，
    /// 必须靠 PATH 里前置的 `mingw64/bin` 才能加载 libgmp/libmpc/libisl，
    /// 否则后端以 STATUS_DLL_NOT_FOUND 秒退、stderr 为空。
    #[test]
    fn toolchain_search_path_prepends_program_directory() {
        let program = std::env::temp_dir().join("red-cell-fake-compiler.exe");
        let path_value = toolchain_search_path(&program).expect("absolute path has a parent dir");
        let first_entry =
            std::env::split_paths(&path_value).next().expect("PATH should contain the tool dir");
        assert_eq!(first_entry, program.parent().expect("program path has a parent directory"));
    }

    #[test]
    fn parse_compiler_diagnostic_gcc_with_column() {
        let diag = parse_compiler_diagnostic(
            "src/core/Inject.c:42:8: error: 'foo' undeclared (first use in this function)",
        )
        .expect("should parse GCC error with column");

        assert_eq!(diag.filename, "src/core/Inject.c");
        assert_eq!(diag.line, 42);
        assert_eq!(diag.column, Some(8));
        assert_eq!(diag.severity, "error");
        assert_eq!(diag.error_code, None);
        assert_eq!(diag.message, "'foo' undeclared (first use in this function)");
    }

    #[test]
    fn parse_compiler_diagnostic_gcc_warning_with_flag() {
        let diag = parse_compiler_diagnostic(
            "src/Demon.c:10:3: warning: unused variable 'x' [-Wunused-variable]",
        )
        .expect("should parse GCC warning with flag");

        assert_eq!(diag.filename, "src/Demon.c");
        assert_eq!(diag.line, 10);
        assert_eq!(diag.column, Some(3));
        assert_eq!(diag.severity, "warning");
        assert_eq!(diag.error_code.as_deref(), Some("-Wunused-variable"));
        assert_eq!(diag.message, "unused variable 'x'");
    }

    #[test]
    fn parse_compiler_diagnostic_gcc_fatal_error_no_column() {
        let diag = parse_compiler_diagnostic(
            "src/Demon.c:1: fatal error: windows.h: No such file or directory",
        )
        .expect("should parse GCC fatal error without column");

        assert_eq!(diag.filename, "src/Demon.c");
        assert_eq!(diag.line, 1);
        assert_eq!(diag.column, None);
        assert_eq!(diag.severity, "fatal error");
        assert_eq!(diag.error_code, None);
        assert!(diag.message.contains("No such file or directory"));
    }

    #[test]
    fn parse_compiler_diagnostic_nasm_error() {
        let diag = parse_compiler_diagnostic(
            "src/asm/HookDetect.x64.asm:55: error: symbol `_start' undefined",
        )
        .expect("should parse NASM error");

        assert_eq!(diag.filename, "src/asm/HookDetect.x64.asm");
        assert_eq!(diag.line, 55);
        assert_eq!(diag.column, None);
        assert_eq!(diag.severity, "error");
        assert_eq!(diag.message, "symbol `_start' undefined");
    }

    #[test]
    fn parse_compiler_diagnostic_nasm_warning() {
        let diag = parse_compiler_diagnostic(
            "src/asm/Sleep.x64.asm:12: warning: uninitialized space declared in non-BSS section",
        )
        .expect("should parse NASM warning");

        assert_eq!(diag.severity, "warning");
        assert_eq!(diag.line, 12);
    }

    #[test]
    fn parse_compiler_diagnostic_returns_none_for_plain_text() {
        assert!(parse_compiler_diagnostic("stub compiler error").is_none());
        assert!(parse_compiler_diagnostic("In file included from foo.c:").is_none());
        assert!(parse_compiler_diagnostic("").is_none());
    }

    #[test]
    fn parse_compiler_diagnostic_returns_none_for_context_line() {
        // GCC indented caret/context lines should not be treated as diagnostics.
        assert!(parse_compiler_diagnostic("   10 |   int x = foo;").is_none());
        assert!(parse_compiler_diagnostic("      |           ^^^").is_none());
    }

    #[test]
    fn extract_gcc_flag_strips_trailing_bracket_flag() {
        let (msg, code) = extract_gcc_flag("unused variable 'x' [-Wunused-variable]");
        assert_eq!(msg, "unused variable 'x'");
        assert_eq!(code.as_deref(), Some("-Wunused-variable"));
    }

    #[test]
    fn extract_gcc_flag_strips_werror_flag() {
        let (msg, code) =
            extract_gcc_flag("deprecated declaration [-Werror=deprecated-declarations]");
        assert_eq!(code.as_deref(), Some("-Werror=deprecated-declarations"));
        assert_eq!(msg, "deprecated declaration");
    }

    #[test]
    fn extract_gcc_flag_no_flag_returns_message_unchanged() {
        let (msg, code) = extract_gcc_flag("'foo' undeclared");
        assert_eq!(msg, "'foo' undeclared");
        assert!(code.is_none());
    }
}
