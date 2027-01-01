//! Realtime clipboard plugin DLL for Specter (WS-E: KCP channel 2610).
//!
//! 屏幕流期间的剪贴板请求走 KCP 下行通道 2610，延迟敏感，原来由 agent 内核的
//! 原生 Win32 实现直接处理。本插件通过 `specter_plugin_realtime`（可选导出）
//! 承接该通道：解码 2610 请求 → 原生剪切板读写 → 编码 2610 回执。
//! 普通 HTTP `CommandClipboard`（2610）在 agent 侧仍走 BOF `clipboard.o`，本插件
//! 的 `handle` 同时实现了同样的原生语义，便于后续完全切换。

#![allow(unsafe_code)]

mod wire;

use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use red_cell_common::clipboard;
use red_cell_common::demon::DemonCommand;
use specter_plugin_api::{
    HostApi, PLUGIN_ABI_VERSION, PLUGIN_ARCH_X64, PLUGIN_STATUS_FAILED,
    PLUGIN_STATUS_INVALID_ARGUMENT, PLUGIN_STATUS_OK, PLUGIN_STATUS_UNSUPPORTED, PluginManifest,
};

/// KCP 实时剪贴板通道号（与 `CommandClipboard` 相同）。
const CLIPBOARD_CHANNEL: u32 = 2610;
/// 插件 manifest 声明的外层命令号。
const CLIPBOARD_COMMAND: u32 = DemonCommand::CommandClipboard as u32;
/// 插件名；必须与 master 资产槽位一致。
const PLUGIN_NAME: &[u8] = b"clip-rt";
/// 插件实现版本。
const PLUGIN_VERSION: u32 = 1;

/// Manifest 声明的命令列表。
static COMMANDS: [u32; 1] = [CLIPBOARD_COMMAND];
/// 懒构造的 manifest。
static MANIFEST: OnceLock<PluginManifest> = OnceLock::new();
/// 宿主回调表；由 `specter_plugin_init` 设置，shutdown 清除。
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

/// 把输出复制到宿主分配的内存里（与 net/token 插件同一约定）。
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

/// 处理一条 2610 请求字节，返回编码后的 2610 回执。
fn handle_clipboard_bytes(payload: &[u8]) -> Result<Vec<u8>, u32> {
    let request = clipboard::decode_request(payload).map_err(|_| PLUGIN_STATUS_INVALID_ARGUMENT)?;
    let response = wire::apply(&request);
    clipboard::encode_response(&response).map_err(|_| PLUGIN_STATUS_FAILED)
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
        // SAFETY: register 来自已校验的 HostApi。
        if unsafe { register(CLIPBOARD_COMMAND) } != 0 {
            HOST.store(ptr::null_mut(), Ordering::Release);
            return PLUGIN_STATUS_FAILED;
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

/// 处理一条普通 `CommandClipboard` 任务（原生剪切板实现）。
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
    if command_id != CLIPBOARD_COMMAND {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    // SAFETY: 调用方保证 payload 可读 payload_len 字节。
    let request = if payload_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(payload, payload_len) }
    };
    match handle_clipboard_bytes(request) {
        Ok(bytes) => emit_output(&bytes, out_data, out_len),
        Err(status) => status,
    }
}

/// 处理一条 KCP 实时下行消息：仅接受通道 2610，回执经 `out_data/out_len` 返回。
///
/// # Safety
/// 非空 `data` 必须可读 `len` 字节；`out_data`/`out_len` 必须有效。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn specter_plugin_realtime(
    channel: u32,
    data: *const u8,
    len: usize,
    out_data: *mut *mut u8,
    out_len: *mut usize,
) -> u32 {
    if out_data.is_null() || out_len.is_null() || (data.is_null() && len != 0) {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    if channel != CLIPBOARD_CHANNEL {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    // SAFETY: 调用方保证 data 可读 len 字节。
    let request = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
    match handle_clipboard_bytes(request) {
        Ok(bytes) => emit_output(&bytes, out_data, out_len),
        Err(status) => status,
    }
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
        assert_eq!(manifest.command_count, 1);
        assert_eq!(manifest.name_len, PLUGIN_NAME.len() as u32);
    }

    #[test]
    fn oversized_request_is_rejected_before_touching_clipboard() {
        use red_cell_common::clipboard::{CLIPBOARD_MAX_BYTES, ClipboardOp, ClipboardRequest};

        let request =
            ClipboardRequest { op: ClipboardOp::Set, text: "a".repeat(CLIPBOARD_MAX_BYTES + 1) };
        assert!(clipboard::encode_request(&request).is_err());
        // 手工拼一条超限的 2610 请求，确认 decode_request 在插件入口就拒绝。
        let mut wire = vec![ClipboardOp::Set.to_u8()];
        wire.extend_from_slice(
            &u32::try_from(CLIPBOARD_MAX_BYTES + 1).unwrap_or(u32::MAX).to_be_bytes(),
        );
        wire.extend_from_slice(&vec![b'a'; CLIPBOARD_MAX_BYTES + 1]);
        assert_eq!(handle_clipboard_bytes(&wire), Err(PLUGIN_STATUS_INVALID_ARGUMENT));
    }
}
