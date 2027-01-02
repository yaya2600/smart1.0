//! Process enumeration, execution, and management handlers.
//!
//! Windows 构建只走内联执行；原生进程枚举实现仅非 Windows 构建与单测使用，
//! 通过 `cfg` 显式排除出 Windows 非测试构建。

#![cfg_attr(all(windows, test), allow(dead_code))]

use std::process::{Command as SysCommand, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use red_cell_common::demon::{DemonCommand, DemonProcessCommand};
#[cfg(not(windows))]
use tracing::debug;
use tracing::{info, warn};

use super::chunk_bof::run_once;
#[cfg(not(windows))]
use super::write_ptr_le;
use super::{
    DispatchResult, Response, decode_utf16le_null, error_output_response, parse_bytes_le,
    parse_u32_le, write_bytes_le, write_u32_le, write_utf16le,
};

/// `CommandProcList` 的任务号（12）。BOF 用它区分 List 与 Command 两种入参。
#[cfg(windows)]
const PROC_SELECTOR_LIST: u32 = 12;

/// `CommandProc` 的任务号（4112 = 0x1010）。BOF 第一字段就是它。
#[cfg(windows)]
const PROC_SELECTOR_COMMAND: u32 = 4112;

/// 仅测试构建直接读取 `.o` 校验 COFF 头；生产构建从 master 下发的资产缓存取。
#[cfg(test)]
static PROC_BOF_OBJECT: std::sync::LazyLock<Vec<u8>> =
    std::sync::LazyLock::new(|| include_bytes!("../../bofs/proc/proc.o").to_vec());

/// 把 BOF selector 映射回 Demon 命令号。
///
/// `CommandProcList` 与 `CommandProc` 在 core 侧走不同的分片解析入口，
/// BOF 回包必须原路挂回，不能统一塞 InlineExecute。
#[cfg(windows)]
fn proc_bof_command(selector: u32) -> DemonCommand {
    if selector == PROC_SELECTOR_LIST {
        DemonCommand::CommandProcList
    } else {
        DemonCommand::CommandProc
    }
}

/// 用 BOF 跑一次 Proc 子命令；失败直接返回错误，不再回落原生实现。
///
/// `selector` 追加在原 payload 前面：BOF 的 `go` 约定第一个 u32 区分
/// ProcList（12）与 CommandProc（4112），其后原样是命令正文。
#[cfg(windows)]
fn run_proc_bof(
    selector: u32,
    payload: &[u8],
    request_id: u32,
    memory_alloc: u32,
) -> DispatchResult {
    let mut args = Vec::with_capacity(4 + payload.len());
    args.extend_from_slice(&selector.to_le_bytes());
    args.extend_from_slice(payload);

    // 分片回包必须挂回原始命令号：core 侧按外层命令选解析器，
    // 挂错号会让分片落进别的回调（静默超时）。两份 tests 也按它断言。
    let command = proc_bof_command(selector);

    let object = match super::asset::object("proc") {
        Ok(object) => object,
        Err(message) => {
            warn!(%message, "CommandProc: BOF asset unavailable");
            return error_output_response(&format!(
                "CommandProc: BOF asset unavailable: {message}"
            ));
        }
    };
    match run_once(&object, &args, request_id, memory_alloc) {
        Ok(chunks) => DispatchResult::MultiRespond(
            chunks.into_iter().map(|chunk| Response::new(command, chunk)).collect(),
        ),
        Err(message) => {
            warn!(%message, "CommandProc: 内联执行失败");
            error_output_response(&format!("CommandProc: 内联执行失败：{message}"))
        }
    }
}

// ─── COMMAND_PROC (0x1010) ────────────────────────────────────────────────────

/// Dispatch a `CommandProc` task to the appropriate process sub-handler.
///
/// Incoming payload (LE): `[subcommand: u32][subcommand-specific args…]`
pub(super) fn handle_proc(payload: &[u8], request_id: u32, memory_alloc: u32) -> DispatchResult {
    let mut offset = 0;
    let subcmd_raw = match parse_u32_le(payload, &mut offset) {
        Ok(v) => v,
        Err(e) => {
            warn!("CommandProc: failed to parse subcommand: {e}");
            return error_output_response(&format!("CommandProc: failed to parse subcommand: {e}"));
        }
    };

    let subcmd = match DemonProcessCommand::try_from(subcmd_raw) {
        Ok(c) => c,
        Err(_) => {
            warn!(subcmd_raw, "CommandProc: unknown subcommand");
            return error_output_response(&format!("CommandProc: unknown subcommand {subcmd_raw}"));
        }
    };

    info!(subcommand = ?subcmd, "CommandProc dispatch");

    #[cfg(not(windows))]
    let _ = request_id;

    // Windows 下 Create 保留原生实现（需要进程元信息 + stdout/stderr 两段回执），
    // 其余子命令只走内联执行。原生实现仅保留给非 Windows 构建与单测。
    #[cfg(windows)]
    {
        match subcmd {
            DemonProcessCommand::Create => handle_proc_create(subcmd_raw, &payload[offset..]),
            _ => run_proc_bof(PROC_SELECTOR_COMMAND, payload, request_id, memory_alloc),
        }
    }

    #[cfg(not(windows))]
    {
        match subcmd {
            DemonProcessCommand::Create => handle_proc_create(subcmd_raw, &payload[offset..]),
            DemonProcessCommand::Modules => handle_proc_modules(subcmd_raw, &payload[offset..]),
            DemonProcessCommand::Grep => handle_proc_grep(subcmd_raw, &payload[offset..]),
            DemonProcessCommand::Memory => handle_proc_memory(subcmd_raw, &payload[offset..]),
            DemonProcessCommand::Kill => handle_proc_kill(subcmd_raw, &payload[offset..]),
        }
    }
}

/// `COMMAND_PROC / Create (4)` — execute a command via the native shell.
///
/// The Havoc client sends Windows paths (`cmd.exe /c <cmd>`); on Linux we
/// strip the `/c ` prefix and invoke `/bin/sh -c <cmd>` instead.
///
/// Incoming args (LE):
/// `[state: u32][path: bytes (UTF-16LE)][args: bytes (UTF-16LE)][piped: u32][verbose: u32]`
///
/// Returns two responses (both using the original `request_id`):
/// 1. `CommandProc` — process metadata (path, PID, success, piped, verbose)
/// 2. `CommandOutput` — captured stdout + stderr
fn handle_proc_create(subcmd_raw: u32, rest: &[u8]) -> DispatchResult {
    let mut offset = 0;

    let process_state = parse_u32_le(rest, &mut offset).unwrap_or(0);

    let process_path_bytes = match parse_bytes_le(rest, &mut offset) {
        Ok(b) => b,
        Err(e) => {
            warn!("ProcCreate: failed to parse process path: {e}");
            return error_output_response(&format!(
                "ProcCreate: failed to parse process path: {e}"
            ));
        }
    };
    let process_path = decode_utf16le_null(&process_path_bytes);

    let process_args_bytes = match parse_bytes_le(rest, &mut offset) {
        Ok(b) => b,
        Err(e) => {
            warn!("ProcCreate: failed to parse process args: {e}");
            return error_output_response(&format!(
                "ProcCreate: failed to parse process args: {e}"
            ));
        }
    };
    let process_args_raw = decode_utf16le_null(&process_args_bytes);

    let piped = parse_u32_le(rest, &mut offset).unwrap_or(0);
    let verbose = parse_u32_le(rest, &mut offset).unwrap_or(0);

    info!(
        path = %process_path,
        args = %process_args_raw,
        piped,
        verbose,
        state = process_state,
        "ProcCreate: executing shell command"
    );

    let (success, pid, output_bytes, exit_code) =
        spawn_shell_command(&process_path, &process_args_raw);

    // Response 1: COMMAND_PROC with process metadata
    // LE format: [subcmd][path bytes][pid][success][piped][verbose]
    let mut proc_payload = Vec::new();
    write_u32_le(&mut proc_payload, subcmd_raw);
    write_utf16le(&mut proc_payload, &process_path);
    write_u32_le(&mut proc_payload, pid);
    write_u32_le(&mut proc_payload, u32::from(success));
    write_u32_le(&mut proc_payload, piped);
    write_u32_le(&mut proc_payload, verbose);

    // Response 2: COMMAND_OUTPUT with captured output and trailing exit code.
    // LE format: [output bytes (UTF-8, length-prefixed)][exit_code: i32 LE]
    // The trailing i32 extends the original Havoc wire format so that the
    // Red Cell teamserver can surface the exit code to callers.  Original
    // Havoc demons do not send the trailing field; the teamserver treats it
    // as optional (reads it only when bytes remain after the string).
    let mut out_payload = Vec::new();
    write_bytes_le(&mut out_payload, &output_bytes);
    out_payload.extend_from_slice(&exit_code.to_le_bytes());

    DispatchResult::MultiRespond(vec![
        Response::new(DemonCommand::CommandProc, proc_payload),
        Response::new(DemonCommand::CommandOutput, out_payload),
    ])
}

/// 解析 Windows 侧原生 Shell 调用方式。
///
/// 区分 `cmd.exe` 与 `powershell.exe` / `pwsh.exe`，避免 PowerShell 脚本被额外套一层 `cmd.exe /c`
/// 导致引号/管道/美元符被二次转义。
#[derive(Debug, Clone, PartialEq, Eq)]
enum WindowsShellInvocation {
    /// 走 `cmd.exe /c <script>`。
    Cmd(String),
    /// 直调 `powershell.exe` / `pwsh.exe -NoProfile -NonInteractive -Command <script>`。
    PowerShell {
        /// 可执行文件路径或命令名（如 `powershell.exe` 或 `pwsh.exe`）。
        executable: String,
        /// 剥除重复 `-NoProfile`/`-NonInteractive`/`-Command` 前缀后的脚本文本。
        script: String,
    },
}

/// 判断目标路径是否指向 PowerShell（`powershell.exe` / `pwsh.exe`）。
fn is_powershell_path(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower == "powershell"
        || lower == "powershell.exe"
        || lower.ends_with("\\powershell.exe")
        || lower.ends_with("/powershell.exe")
        || lower == "pwsh"
        || lower == "pwsh.exe"
        || lower.ends_with("\\pwsh.exe")
        || lower.ends_with("/pwsh.exe")
}

/// 剥除已由服务端预拼好的 `-NoProfile -NonInteractive -Command` 前缀，避免重复叠加参数。
fn strip_powershell_prefix(args: &str) -> String {
    let mut rest = args.trim_start();
    loop {
        let lower = rest.to_ascii_lowercase();
        if let Some(after) = lower
            .strip_prefix("-noprofile")
            .or_else(|| lower.strip_prefix("-nop"))
            .or_else(|| lower.strip_prefix("-noninteractive"))
            .or_else(|| lower.strip_prefix("-noni"))
            .or_else(|| lower.strip_prefix("-executionpolicy bypass"))
        {
            let consumed = rest.len() - after.len();
            if rest.as_bytes().get(consumed).is_none_or(|b| b.is_ascii_whitespace()) {
                rest = rest[consumed..].trim_start();
                continue;
            }
        }
        for flag in ["-command ", "-c "] {
            if lower.starts_with(flag) {
                return rest[flag.len()..].trim_start().to_string();
            }
        }
        return rest.to_string();
    }
}

/// 将 `CommandProc::Create` 的 `(process_path, process_args)` 归一成 Windows 原生 Shell 调用方案。
fn resolve_windows_shell(process_path: &str, process_args: &str) -> WindowsShellInvocation {
    if is_powershell_path(process_path) {
        return WindowsShellInvocation::PowerShell {
            executable: process_path.trim().to_string(),
            script: strip_powershell_prefix(process_args),
        };
    }
    WindowsShellInvocation::Cmd(translate_to_shell_cmd(process_path, process_args))
}

/// Execute a shell command via the platform-native shell and return
/// `(success, child_pid, captured_output)`.
///
/// On **Windows**:
/// - `powershell.exe` / `pwsh.exe` is launched directly with `-NoProfile -NonInteractive -Command`.
/// - All other shell invocations run through `cmd.exe /c <shell_cmd>`.
///
/// On **Unix** (Linux / macOS — used in CI and cross-compile test builds) the
/// command is translated from the Windows `cmd.exe /c` style and run via
/// `/bin/sh -c`.
#[cfg(windows)]
fn spawn_shell_command(process_path: &str, process_args: &str) -> (bool, u32, Vec<u8>, i32) {
    let child_result = match resolve_windows_shell(process_path, process_args) {
        WindowsShellInvocation::PowerShell { executable, script } => {
            info!(executable = %executable, script = %script, "running natively via PowerShell");
            SysCommand::new(&executable)
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        }
        WindowsShellInvocation::Cmd(shell_cmd) => {
            info!(shell_cmd = %shell_cmd, "running via cmd.exe /c");
            // 必须用 raw_arg：`Command::arg` 会按 CreateProcess 规则把命令里的引号
            // 转义成 `\"`；cmd.exe 不认反斜杠转义，会把 `reg query "HKLM\..."` 里的引号
            // 当成普通字符，最终传给 reg.exe 的项名多出一个前导反斜杠，实测报
            // “系统找不到指定的注册表项或值”。raw_arg 把整段命令行原样交给 cmd.exe，
            // 行为与手工在 cmd 里执行一致（与 uninstall.rs 的自删除实现同一处理）。
            SysCommand::new("cmd.exe")
                .raw_arg("/c")
                .raw_arg(&shell_cmd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        }
    };
    match child_result {
        Ok(child) => {
            let child_pid = child.id();
            match child.wait_with_output() {
                Ok(o) => {
                    let exit_code = o.status.code().unwrap_or(-1);
                    let mut combined = o.stdout;
                    if !o.stderr.is_empty() {
                        if !combined.is_empty() {
                            combined.push(b'\n');
                        }
                        combined.extend_from_slice(&o.stderr);
                    }
                    (true, child_pid, combined, exit_code)
                }
                Err(e) => {
                    warn!("ProcCreate: wait_with_output failed: {e}");
                    (true, child_pid, format!("error: {e}").into_bytes(), -1)
                }
            }
        }
        Err(e) => {
            warn!("ProcCreate: shell spawn failed: {e}");
            (false, 0u32, format!("error: {e}").into_bytes(), -1)
        }
    }
}

#[cfg(not(windows))]
fn spawn_shell_command(process_path: &str, process_args: &str) -> (bool, u32, Vec<u8>, i32) {
    // Translate Windows cmd.exe /c <cmd> style to a POSIX shell command.
    let shell_cmd = translate_to_shell_cmd(process_path, process_args);
    info!(shell_cmd = %shell_cmd, "running via /bin/sh -c");
    match SysCommand::new("/bin/sh")
        .arg("-c")
        .arg(&shell_cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => {
            let child_pid = child.id();
            match child.wait_with_output() {
                Ok(o) => {
                    let exit_code = o.status.code().unwrap_or(-1);
                    let mut combined = o.stdout;
                    if !o.stderr.is_empty() {
                        if !combined.is_empty() {
                            combined.push(b'\n');
                        }
                        combined.extend_from_slice(&o.stderr);
                    }
                    (true, child_pid, combined, exit_code)
                }
                Err(e) => {
                    warn!("ProcCreate: wait_with_output failed: {e}");
                    (true, child_pid, format!("error: {e}").into_bytes(), -1)
                }
            }
        }
        Err(e) => {
            warn!("ProcCreate: /bin/sh spawn failed: {e}");
            (false, 0u32, format!("error: {e}").into_bytes(), -1)
        }
    }
}

/// Convert a Windows-style process invocation to a POSIX shell command string.
///
/// The Havoc `shell` client command sends `cmd.exe` as the process path and
/// `/c <command>` as the arguments.  On Linux we strip the `/c ` prefix and
/// run the remainder with `/bin/sh`.  For any other invocation we fall back to
/// running the path directly with the given arguments.
pub(super) fn translate_to_shell_cmd(path: &str, args: &str) -> String {
    let args_trim = args.trim_start();
    let args_lower = args_trim.to_ascii_lowercase();

    if args_lower.starts_with("cmd.exe /c") {
        return args_trim["cmd.exe /c".len()..].trim_start().to_string();
    }

    let path_lower = path.to_ascii_lowercase();
    let is_cmd_path = !path.is_empty()
        && (path_lower.ends_with("cmd.exe")
            || path_lower.ends_with("\\cmd")
            || path_lower == "cmd.exe"
            || path_lower == "cmd");

    if is_cmd_path {
        let rest = strip_leading_quoted_cmd_executable(args_trim);
        let rest_lower = rest.to_ascii_lowercase();
        if rest_lower.starts_with("/c ") {
            return rest[3..].trim_start().to_string();
        }
        if rest_lower.starts_with("/c") && rest.len() > 2 {
            return rest[2..].trim_start().to_string();
        }
    }

    if args_lower.starts_with("/c ") {
        return args_trim[3..].to_string();
    }
    if args_lower.starts_with("/c") && args_trim.len() > 2 {
        return args_trim[2..].trim_start().to_string();
    }

    if args.is_empty() { path.to_string() } else { format!("{path} {args}") }
}

fn strip_leading_quoted_cmd_executable(args_trim: &str) -> &str {
    if !args_trim.starts_with('"') {
        return args_trim;
    }
    if let Some(end) = args_trim[1..].find('"') {
        return args_trim[1 + end + 1..].trim_start();
    }
    args_trim
}

// ─── Internal data types ─────────────────────────────────────────────────────

/// One entry in a process list snapshot.
#[cfg(any(not(windows), test))]
struct ProcessInfo {
    name: String,
    pid: u32,
    ppid: u32,
    session_id: u32,
    num_threads: u32,
    is_wow64: bool,
    user: String,
}

/// One loaded module (DLL / shared library) in a process.
#[cfg(any(not(windows), test))]
struct ModuleInfo {
    /// Module file name (UTF-8 / ASCII).
    name: String,
    /// Base address of the loaded module image.
    base_addr: u64,
}

/// One result entry from a process-name grep.
#[cfg(any(not(windows), test))]
struct GrepMatch {
    name: String,
    pid: u32,
    ppid: u32,
    user: String,
    /// Architecture value sent on wire: 86 = x86 (WOW64), 64 = x64 native.
    arch: u32,
}

/// Convert a WOW64 flag to the wire arch value used by the Demon protocol.
///
/// Mirrors Phantom's encoding: `is_wow64 ? 86 : 64`.
#[cfg(any(not(windows), test))]
pub(super) fn arch_from_wow64(is_wow64: bool) -> u32 {
    if is_wow64 { 86 } else { 64 }
}

/// One virtual-memory region from a process address-space query.
#[cfg(any(not(windows), test))]
struct MemRegion {
    base_addr: u64,
    /// Region size in bytes, truncated to u32 to match Demon's `PackageAddInt32`.
    region_size: u32,
    alloc_protect: u32,
    state: u32,
    mem_type: u32,
}

// ─── Platform-specific process/memory helpers ─────────────────────────────────

// ── Windows ──────────────────────────────────────────────────────────────────

#[cfg(all(windows, test))]
#[allow(unsafe_code, dead_code)]
fn enum_processes() -> Vec<ProcessInfo> {
    use std::mem;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        IsWow64Process, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let mut result = Vec::new();
    // SAFETY: CreateToolhelp32Snapshot, Process32FirstW/NextW, and CloseHandle
    // are safe to call with these arguments; PROCESSENTRY32W is zeroed before use.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return result;
        }
        let mut entry: PROCESSENTRY32W = mem::zeroed();
        entry.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot, &mut entry) == 0 {
            CloseHandle(snapshot);
            return result;
        }
        loop {
            let null_pos =
                entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..null_pos]).to_string();

            let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
            let mut is_wow: i32 = 0;
            if !hproc.is_null() {
                IsWow64Process(hproc, &mut is_wow);
                CloseHandle(hproc);
            }

            result.push(ProcessInfo {
                name,
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                session_id: 0,
                num_threads: entry.cntThreads,
                is_wow64: is_wow != 0,
                user: String::new(),
            });

            if Process32NextW(snapshot, &mut entry) == 0 {
                break;
            }
        }
        CloseHandle(snapshot);
    }
    result
}

#[cfg(all(windows, test))]
#[allow(unsafe_code, dead_code)]
fn enum_modules(pid: u32) -> Vec<ModuleInfo> {
    use std::mem;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    };

    let mut result = Vec::new();
    // SAFETY: CreateToolhelp32Snapshot, Module32FirstW/NextW, and CloseHandle
    // are safe to call with these arguments; MODULEENTRY32W is zeroed before use.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
        if snapshot == INVALID_HANDLE_VALUE {
            return result;
        }
        let mut entry: MODULEENTRY32W = mem::zeroed();
        entry.dwSize = mem::size_of::<MODULEENTRY32W>() as u32;
        if Module32FirstW(snapshot, &mut entry) == 0 {
            CloseHandle(snapshot);
            return result;
        }
        loop {
            let null_pos =
                entry.szModule.iter().position(|&c| c == 0).unwrap_or(entry.szModule.len());
            let name = String::from_utf16_lossy(&entry.szModule[..null_pos]).to_string();
            let base_addr = entry.modBaseAddr as u64;
            result.push(ModuleInfo { name, base_addr });
            if Module32NextW(snapshot, &mut entry) == 0 {
                break;
            }
        }
        CloseHandle(snapshot);
    }
    result
}

#[cfg(all(windows, test))]
#[allow(dead_code)]
fn grep_processes(name_filter: &str) -> Vec<GrepMatch> {
    let filter_lower = name_filter.to_lowercase();
    enum_processes()
        .into_iter()
        .filter(|p| p.name.to_lowercase().contains(&filter_lower))
        .map(|p| GrepMatch {
            arch: arch_from_wow64(p.is_wow64),
            name: p.name,
            pid: p.pid,
            ppid: p.ppid,
            user: p.user,
        })
        .collect()
}

#[cfg(all(windows, test))]
#[allow(unsafe_code, dead_code)]
fn query_memory(pid: u32, protect_filter: u32) -> Vec<MemRegion> {
    use std::mem;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQueryEx};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_ALL_ACCESS};

    let mut result = Vec::new();
    // SAFETY: OpenProcess, VirtualQueryEx, and CloseHandle are called with
    // valid arguments; MEMORY_BASIC_INFORMATION is zeroed before use.
    unsafe {
        let hprocess = OpenProcess(PROCESS_ALL_ACCESS, 0, pid);
        if hprocess.is_null() {
            return result;
        }
        let mut offset: usize = 0;
        loop {
            let mut mem_info: MEMORY_BASIC_INFORMATION = mem::zeroed();
            let bytes = VirtualQueryEx(
                hprocess,
                offset as *const _,
                &mut mem_info,
                mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            if bytes == 0 {
                break;
            }
            let next_addr = (mem_info.BaseAddress as usize).wrapping_add(mem_info.RegionSize);
            offset = next_addr;

            if mem_info.Type != MEM_FREE && mem_info.AllocationBase as usize != 0 {
                let add = protect_filter == 0 || protect_filter == mem_info.AllocationProtect;
                if add {
                    #[allow(clippy::cast_possible_truncation)]
                    result.push(MemRegion {
                        base_addr: mem_info.BaseAddress as u64,
                        region_size: mem_info.RegionSize as u32,
                        alloc_protect: mem_info.AllocationProtect,
                        state: mem_info.State,
                        mem_type: mem_info.Type,
                    });
                }
            }
        }
        CloseHandle(hprocess);
    }
    result
}

#[cfg(all(windows, test))]
#[allow(unsafe_code, dead_code)]
fn kill_process(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    // SAFETY: OpenProcess, TerminateProcess, and CloseHandle are called with
    // valid handle values; the handle is closed before return.
    unsafe {
        let hprocess = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if hprocess.is_null() {
            return false;
        }
        let success = TerminateProcess(hprocess, 0) != 0;
        CloseHandle(hprocess);
        success
    }
}

// ── Linux / non-Windows ───────────────────────────────────────────────────────

#[cfg(not(windows))]
fn enum_processes() -> Vec<ProcessInfo> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut result = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Ok(pid) = fname.to_string_lossy().parse::<u32>() else { continue };
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let mut name = String::new();
        let mut ppid = 0u32;
        let mut threads = 0u32;
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("Name:\t") {
                name = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("PPid:\t") {
                ppid = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("Threads:\t") {
                threads = v.trim().parse().unwrap_or(0);
            }
        }
        if name.is_empty() {
            continue;
        }
        result.push(ProcessInfo {
            name,
            pid,
            ppid,
            session_id: 0,
            num_threads: threads,
            is_wow64: false,
            user: String::new(),
        });
    }
    result
}

#[cfg(not(windows))]
fn enum_modules(pid: u32) -> Vec<ModuleInfo> {
    let maps_path =
        if pid == 0 { String::from("/proc/self/maps") } else { format!("/proc/{pid}/maps") };
    let Ok(content) = std::fs::read_to_string(&maps_path) else { return Vec::new() };
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    for line in content.lines() {
        let mut parts = line.splitn(6, ' ');
        let addr_range = parts.next().unwrap_or("");
        // skip perms, offset, dev, inode
        let _ = parts.next();
        let _ = parts.next();
        let _ = parts.next();
        let _ = parts.next();
        let path = parts.next().map(str::trim).unwrap_or("").trim_start();
        if path.is_empty() || (!path.ends_with(".so") && !path.contains(".so.")) {
            continue;
        }
        if !seen.insert(path.to_string()) {
            continue;
        }
        let base_addr =
            addr_range.split('-').next().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
        let name = std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        result.push(ModuleInfo { name, base_addr });
    }
    result
}

#[cfg(not(windows))]
fn grep_processes(name_filter: &str) -> Vec<GrepMatch> {
    let filter_lower = name_filter.to_lowercase();
    enum_processes()
        .into_iter()
        .filter(|p| p.name.to_lowercase().contains(&filter_lower))
        .map(|p| GrepMatch {
            arch: arch_from_wow64(p.is_wow64),
            name: p.name,
            pid: p.pid,
            ppid: p.ppid,
            user: p.user,
        })
        .collect()
}

#[cfg(not(windows))]
fn query_memory(pid: u32, protect_filter: u32) -> Vec<MemRegion> {
    let maps_path =
        if pid == 0 { String::from("/proc/self/maps") } else { format!("/proc/{pid}/maps") };
    let Ok(content) = std::fs::read_to_string(&maps_path) else { return Vec::new() };
    // Commit/private/mapped constants mirroring Windows MEM_* values for testing
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_PRIVATE: u32 = 0x2_0000;
    const MEM_MAPPED: u32 = 0x4_0000;
    let mut result = Vec::new();
    for line in content.lines() {
        let mut parts = line.splitn(6, ' ');
        let addr_range = parts.next().unwrap_or("");
        let perms = parts.next().unwrap_or("");
        let mut addr_iter = addr_range.split('-');
        let start = addr_iter.next().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
        let end = addr_iter.next().and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
        if end <= start {
            continue;
        }
        let perms_bytes = perms.as_bytes();
        let r = perms_bytes.first().copied() == Some(b'r');
        let w = perms_bytes.get(1).copied() == Some(b'w');
        let x = perms_bytes.get(2).copied() == Some(b'x');
        let alloc_protect: u32 = match (r, w, x) {
            (true, false, true) => 0x20,  // PAGE_EXECUTE_READ
            (true, true, true) => 0x40,   // PAGE_EXECUTE_READWRITE
            (true, true, false) => 0x04,  // PAGE_READWRITE
            (true, false, false) => 0x02, // PAGE_READONLY
            _ => 0x01,                    // PAGE_NOACCESS
        };
        if protect_filter != 0 && protect_filter != alloc_protect {
            continue;
        }
        let is_shared = perms_bytes.get(3).copied() == Some(b's');
        let mem_type = if is_shared { MEM_MAPPED } else { MEM_PRIVATE };
        #[allow(clippy::cast_possible_truncation)]
        let region_size = (end - start).min(u64::from(u32::MAX)) as u32;
        result.push(MemRegion {
            base_addr: start,
            region_size,
            alloc_protect,
            state: MEM_COMMIT,
            mem_type,
        });
    }
    result
}

#[cfg(not(windows))]
fn kill_process(pid: u32) -> bool {
    SysCommand::new("kill")
        .arg("-9")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// ─── COMMAND_PROC_LIST (12) ───────────────────────────────────────────────────

/// Handle a `CommandProcList` task: enumerate all running processes and return
/// the list in the wire format expected by the Red Cell teamserver.
///
/// Incoming payload (LE): `[process_ui: u32]`
///
/// Outgoing payload (LE):
/// `[process_ui: u32]` then per process:
/// `[name: utf16le][pid: u32][is_wow64: u32][ppid: u32][session: u32][threads: u32][user: utf16le]`
pub(super) fn handle_proc_list(
    payload: &[u8],
    request_id: u32,
    memory_alloc: u32,
) -> DispatchResult {
    #[cfg(windows)]
    {
        run_proc_bof(PROC_SELECTOR_LIST, payload, request_id, memory_alloc)
    }

    #[cfg(not(windows))]
    {
        let _ = (request_id, memory_alloc);
        let mut offset = 0;
        let process_ui = parse_u32_le(payload, &mut offset).unwrap_or(0);
        let processes = enum_processes();
        let mut response = Vec::new();
        write_u32_le(&mut response, process_ui);
        for p in &processes {
            write_utf16le(&mut response, &p.name);
            write_u32_le(&mut response, p.pid);
            write_u32_le(&mut response, u32::from(p.is_wow64));
            write_u32_le(&mut response, p.ppid);
            write_u32_le(&mut response, p.session_id);
            write_u32_le(&mut response, p.num_threads);
            write_utf16le(&mut response, &p.user);
        }
        DispatchResult::Respond(Response::new(DemonCommand::CommandProcList, response))
    }
}

// ─── COMMAND_PROC / Modules (2) ──────────────────────────────────────────────

/// Handle `CommandProc / Modules`: enumerate loaded modules in a process.
///
/// Incoming args (LE): `[pid: u32]` (0 = current process)
///
/// Outgoing payload (LE):
/// `[subcmd: u32][pid: u32]` then per module: `[name: bytes][base_addr: u64]`
#[cfg(not(windows))]
fn handle_proc_modules(subcmd_raw: u32, rest: &[u8]) -> DispatchResult {
    let mut offset = 0;
    let pid = parse_u32_le(rest, &mut offset).unwrap_or(0);
    let modules = enum_modules(pid);
    let mut payload = Vec::new();
    write_u32_le(&mut payload, subcmd_raw);
    write_u32_le(&mut payload, pid);
    for m in &modules {
        write_bytes_le(&mut payload, m.name.as_bytes());
        write_ptr_le(&mut payload, m.base_addr);
    }
    DispatchResult::Respond(Response::new(DemonCommand::CommandProc, payload))
}

// ─── COMMAND_PROC / Grep (3) ─────────────────────────────────────────────────

/// Handle `CommandProc / Grep`: find processes matching a name substring.
///
/// Incoming args (LE): `[name: bytes (UTF-16LE, length-prefixed)]`
///
/// Outgoing payload (LE):
/// `[subcmd: u32]` then per match:
/// `[name: utf16le][pid: u32][ppid: u32][user: utf16le][arch: u32]`
#[cfg(not(windows))]
fn handle_proc_grep(subcmd_raw: u32, rest: &[u8]) -> DispatchResult {
    let mut offset = 0;
    let name_bytes = match parse_bytes_le(rest, &mut offset) {
        Ok(b) => b,
        Err(e) => {
            warn!("ProcGrep: failed to parse process name: {e}");
            return error_output_response(&format!("ProcGrep: failed to parse process name: {e}"));
        }
    };
    let name = decode_utf16le_null(&name_bytes);
    let matches = grep_processes(&name);
    let mut payload = Vec::new();
    write_u32_le(&mut payload, subcmd_raw);
    for m in &matches {
        write_utf16le(&mut payload, &m.name);
        write_u32_le(&mut payload, m.pid);
        write_u32_le(&mut payload, m.ppid);
        write_utf16le(&mut payload, &m.user);
        write_u32_le(&mut payload, m.arch);
    }
    DispatchResult::Respond(Response::new(DemonCommand::CommandProc, payload))
}

// ─── COMMAND_PROC / Memory (6) ───────────────────────────────────────────────

/// Handle `CommandProc / Memory`: query virtual memory regions of a process.
///
/// Incoming args (LE): `[pid: u32][protection_filter: u32]`
/// (protection_filter == 0 means return all regions)
///
/// Outgoing payload (LE):
/// `[subcmd: u32][pid: u32][protection: u32]` then per region:
/// `[base_addr: u64][region_size: u32][alloc_protect: u32][state: u32][type: u32]`
#[cfg(not(windows))]
fn handle_proc_memory(subcmd_raw: u32, rest: &[u8]) -> DispatchResult {
    let mut offset = 0;
    let pid = match parse_u32_le(rest, &mut offset) {
        Ok(v) => v,
        Err(e) => {
            warn!("ProcMemory: failed to parse pid: {e}");
            return error_output_response(&format!("ProcMemory: failed to parse pid: {e}"));
        }
    };
    let protect_filter = parse_u32_le(rest, &mut offset).unwrap_or(0);
    let regions = query_memory(pid, protect_filter);
    let mut payload = Vec::new();
    write_u32_le(&mut payload, subcmd_raw);
    write_u32_le(&mut payload, pid);
    write_u32_le(&mut payload, protect_filter);
    for r in &regions {
        write_ptr_le(&mut payload, r.base_addr);
        write_u32_le(&mut payload, r.region_size);
        write_u32_le(&mut payload, r.alloc_protect);
        write_u32_le(&mut payload, r.state);
        write_u32_le(&mut payload, r.mem_type);
    }
    DispatchResult::Respond(Response::new(DemonCommand::CommandProc, payload))
}

// ─── COMMAND_PROC / Kill (7) ─────────────────────────────────────────────────

/// Handle `CommandProc / Kill`: terminate a process by PID.
///
/// Incoming args (LE): `[pid: u32]`
///
/// Outgoing payload (LE): `[subcmd: u32][success: u32][pid: u32]`
#[cfg(not(windows))]
fn handle_proc_kill(subcmd_raw: u32, rest: &[u8]) -> DispatchResult {
    let mut offset = 0;
    let pid = match parse_u32_le(rest, &mut offset) {
        Ok(v) => v,
        Err(e) => {
            warn!("ProcKill: failed to parse pid: {e}");
            return error_output_response(&format!("ProcKill: failed to parse pid: {e}"));
        }
    };
    let success = kill_process(pid);
    let mut payload = Vec::new();
    write_u32_le(&mut payload, subcmd_raw);
    write_u32_le(&mut payload, u32::from(success));
    write_u32_le(&mut payload, pid);
    DispatchResult::Respond(Response::new(DemonCommand::CommandProc, payload))
}

// ─── BOF 结构测试 ─────────────────────────────────────────────────────────────

#[cfg(all(test, windows))]
mod proc_bof_tests {
    use super::PROC_BOF_OBJECT;

    /// COFF 头：机种必须是 x86-64（0x8664），节数不能为 0。
    ///
    /// 防的是误提交 ELF / PE 可执行文件或空文件；重新生成请用
    /// `bofs/build-bof.ps1`。
    #[test]
    fn proc_bof_is_x64_coff() {
        assert!(PROC_BOF_OBJECT.len() > 20, "BOF 目标文件过短");
        let machine = u16::from_le_bytes([PROC_BOF_OBJECT[0], PROC_BOF_OBJECT[1]]);
        let sections = u16::from_le_bytes([PROC_BOF_OBJECT[2], PROC_BOF_OBJECT[3]]);
        assert_eq!(machine, 0x8664, "BOF 必须是 x86-64 COFF");
        assert!(sections > 0, "BOF 至少要有一个节");
    }

    #[test]
    fn resolve_windows_shell_dispatches_powershell_natively() {
        assert_eq!(
            super::resolve_windows_shell(
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                "-NoProfile -NonInteractive -Command Get-Process | Select-Object -First 3",
            ),
            super::WindowsShellInvocation::PowerShell {
                executable: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into(),
                script: "Get-Process | Select-Object -First 3".into(),
            }
        );
        assert_eq!(
            super::resolve_windows_shell("pwsh.exe", "$PSVersionTable.PSVersion"),
            super::WindowsShellInvocation::PowerShell {
                executable: "pwsh.exe".into(),
                script: "$PSVersionTable.PSVersion".into(),
            }
        );
        assert_eq!(
            super::resolve_windows_shell(r"C:\Windows\System32\cmd.exe", "/c whoami /all"),
            super::WindowsShellInvocation::Cmd("whoami /all".into()),
        );
    }
}
