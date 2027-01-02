//! Persistence subsystem plugin DLL for Specter (WS-E).
//!
//! 承接 `CommandPersist`（3000）与 `CommandUninstall`（3010）：安装/移除七种持久化，
//! 卸载时逐项清理、自删除与「回包后退出」信号。插件把结果编码成 `[kind u8][UTF-8 text]`
//! 交回宿主，由宿主按原协议包装成 `CommandOutput` / `BeaconOutput` / `RespondThenExit`。

#![allow(unsafe_code)]

mod persist;
mod uninstall;
mod wire;

use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use red_cell_common::demon::DemonCommand;
use specter_plugin_api::{
    HostApi, PLUGIN_ABI_VERSION, PLUGIN_ARCH_X64, PLUGIN_STATUS_FAILED,
    PLUGIN_STATUS_INVALID_ARGUMENT, PLUGIN_STATUS_OK, PLUGIN_STATUS_UNSUPPORTED, PluginManifest,
};

pub(crate) use wire::{parse_bytes_le, parse_u32_le};

/// 持久化命令号（与 `CommandPersist` 相同）。
const PERSIST_COMMAND: u32 = DemonCommand::CommandPersist as u32;
/// 卸载命令号（与 `CommandUninstall` 相同）。
const UNINSTALL_COMMAND: u32 = DemonCommand::CommandUninstall as u32;
/// 插件名；必须与 master 资产槽位一致。
const PLUGIN_NAME: &[u8] = b"persist";
/// 插件实现版本。
const PLUGIN_VERSION: u32 = 1;
/// 成功文本结果：宿主包装为 `CommandOutput`。
const RESULT_OUTPUT: u8 = 0;
/// 失败文本结果：宿主包装为 `BeaconOutput` / `ErrorMessage`。
const RESULT_ERROR: u8 = 1;
/// 成功文本结果，且宿主回包后应退出进程（卸载命令）。
const RESULT_OUTPUT_THEN_EXIT: u8 = 2;

/// Manifest 声明的命令列表。
static COMMANDS: [u32; 2] = [PERSIST_COMMAND, UNINSTALL_COMMAND];
/// 懒构造的 manifest。
static MANIFEST: OnceLock<PluginManifest> = OnceLock::new();
/// 宿主回调表；由 `specter_plugin_init` 设置，shutdown 清除。
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

/// 插件处理器返回的结构化结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PluginResult {
    /// 成功，文本经 `CommandOutput` 回给操作员。
    Output(String),
    /// 失败，文本经 `BeaconOutput`（`ErrorMessage`）回给操作员。
    Error(String),
    /// 成功，文本回包后结束 Agent 进程。
    OutputThenExit(String),
}

impl PluginResult {
    /// 编码为 `[kind u8][UTF-8 text]`。
    fn encode(self) -> Vec<u8> {
        let (kind, text) = match self {
            Self::Output(text) => (RESULT_OUTPUT, text),
            Self::Error(text) => (RESULT_ERROR, text),
            Self::OutputThenExit(text) => (RESULT_OUTPUT_THEN_EXIT, text),
        };
        let bytes = text.into_bytes();
        let mut out = Vec::with_capacity(1 + bytes.len());
        out.push(kind);
        out.extend_from_slice(&bytes);
        out
    }
}

/// 成功文本结果。
pub(crate) fn text_output_response(text: &str) -> PluginResult {
    PluginResult::Output(text.to_owned())
}

/// 失败文本结果。
pub(crate) fn error_output_response(text: &str) -> PluginResult {
    PluginResult::Error(text.to_owned())
}

/// 把输出复制到宿主分配的内存里（与其它插件同一约定）。
fn emit_output(bytes: &[u8], out_data: *mut *mut u8, out_len: *mut usize) -> u32 {
    if out_data.is_null() || out_len.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: 宿主传入的两个输出指针在本次调用内有效。
    unsafe {
        *out_data = ptr::null_mut();
        *out_len = 0;
    }
    if bytes.is_empty() {
        return PLUGIN_STATUS_OK;
    }
    let host = HOST.load(Ordering::Acquire);
    if host.is_null() {
        return PLUGIN_STATUS_FAILED;
    }
    // SAFETY: host 指向宿主在插件生命周期内保持有效的 HostApi。
    let Some(alloc) = (unsafe { (*host).alloc }) else {
        return PLUGIN_STATUS_FAILED;
    };
    // SAFETY: alloc 是通过 HostApi 校验过的宿主分配器。
    let buffer = unsafe { alloc(bytes.len()) };
    if buffer.is_null() {
        return PLUGIN_STATUS_FAILED;
    }
    // SAFETY: buffer 至少有 bytes.len() 字节，源与目标不重叠。
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        *out_data = buffer;
        *out_len = bytes.len();
    }
    PLUGIN_STATUS_OK
}

/// 初始化插件并校验宿主 ABI。
///
/// # Safety
/// `host` 必须指向在插件生命周期内有效的 `HostApi`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn specter_plugin_init(host: *const HostApi) -> u32 {
    if host.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: 调用方保证 host 非空且指向有效 HostApi。
    let api = unsafe { &*host };
    if api.version != PLUGIN_ABI_VERSION
        || (api.size as usize) < std::mem::size_of::<HostApi>()
        || api.alloc.is_none()
        || api.free.is_none()
    {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    HOST.store(host.cast_mut(), Ordering::Release);
    if let Some(register) = api.register_command {
        for command in COMMANDS {
            // SAFETY: register 来自已校验的 HostApi。
            if unsafe { register(command) } != 0 {
                HOST.store(ptr::null_mut(), Ordering::Release);
                return PLUGIN_STATUS_FAILED;
            }
        }
    }
    PLUGIN_STATUS_OK
}

/// 返回懒构造的 manifest。
fn manifest() -> &'static PluginManifest {
    MANIFEST.get_or_init(|| PluginManifest {
        abi_version: PLUGIN_ABI_VERSION,
        name: PLUGIN_NAME.as_ptr() as usize,
        name_len: PLUGIN_NAME.len() as u32,
        version: PLUGIN_VERSION,
        arch: PLUGIN_ARCH_X64,
        commands: COMMANDS.as_ptr() as usize,
        command_count: COMMANDS.len() as u32,
    })
}

/// 返回静态插件 manifest。
#[unsafe(no_mangle)]
pub extern "C" fn specter_plugin_manifest() -> *const PluginManifest {
    manifest()
}

/// 处理 `CommandPersist` 或 `CommandUninstall`。
///
/// # Safety
/// 非空 `payload` 必须可读 `payload_len` 字节；`out_data`/`out_len` 必须有效。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn specter_plugin_handle(
    command_id: u32,
    payload: *const u8,
    payload_len: usize,
    out_data: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    if out_data.is_null() || out_len.is_null() || (payload.is_null() && payload_len != 0) {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    let result = match command_id {
        PERSIST_COMMAND => {
            // SAFETY: 调用方保证 payload 可读 payload_len 字节。
            let request = if payload_len == 0 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(payload, payload_len) }
            };
            persist::handle_persist(request)
        }
        UNINSTALL_COMMAND => {
            // SAFETY: 同上。
            let request = if payload_len == 0 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(payload, payload_len) }
            };
            uninstall::handle_uninstall(request)
        }
        _ => return PLUGIN_STATUS_UNSUPPORTED,
    };
    emit_output(&result.encode(), out_data, out_len)
}

/// 停止接受调用；随后宿主负责 FreeLibrary。
#[unsafe(no_mangle)]
pub extern "C" fn specter_plugin_shutdown() -> u32 {
    HOST.store(ptr::null_mut(), Ordering::Release);
    PLUGIN_STATUS_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_matches_abi() {
        let manifest = manifest();
        assert_eq!(manifest.abi_version, PLUGIN_ABI_VERSION);
        assert_eq!(manifest.arch, PLUGIN_ARCH_X64);
        assert_eq!(manifest.command_count, 2);
        assert_eq!(manifest.name_len, PLUGIN_NAME.len() as u32);
    }

    #[test]
    fn result_encoding_preserves_kind_and_text() {
        assert_eq!(PluginResult::Output("ok".into()).encode(), b"\x00ok");
        assert_eq!(PluginResult::Error("bad".into()).encode(), b"\x01bad");
        assert_eq!(PluginResult::OutputThenExit("bye".into()).encode(), b"\x02bye");
    }
}
