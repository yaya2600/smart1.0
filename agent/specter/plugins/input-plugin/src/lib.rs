//! Realtime keyboard/mouse input plugin for Specter (WS-E: KCP channel 2600).
//!
//! 屏幕流期间键鼠输入走 KCP 下行 2600，对延迟极敏感。本插件通过
//! `specter_plugin_realtime` 承接该通道：宿主在 2600 批次前加 17 字节上下文头
//! `[has_rect u8][left/top/right/bottom i32 LE]`（当前采集显示器矩形），插件按该
//! 矩形把画布归一化坐标换算到虚拟桌面坐标后调用 `SendInput`。
//! 成功时不回包（输入批按 8～16 ms 合批下发，逐批回执会刷满控制通道）。

#![allow(unsafe_code)]

mod input;

use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use red_cell_common::demon::DemonCommand;
use specter_plugin_api::{
    HostApi, PLUGIN_ABI_VERSION, PLUGIN_ARCH_X64, PLUGIN_STATUS_FAILED,
    PLUGIN_STATUS_INVALID_ARGUMENT, PLUGIN_STATUS_OK, PLUGIN_STATUS_UNSUPPORTED, PluginManifest,
};

/// KCP 实时输入通道号（与 `CommandInput` 相同）。
const INPUT_CHANNEL: u32 = 2600;
/// 插件 manifest 声明的外层命令号。
const INPUT_COMMAND: u32 = DemonCommand::CommandInput as u32;
/// 插件名；必须与 master 资产槽位一致。
const PLUGIN_NAME: &[u8] = b"input-rt";
/// 插件实现版本。
const PLUGIN_VERSION: u32 = 1;
/// 宿主上下文头长度：1 字节存在位 + 4 个 i32（16 字节）。
const INPUT_CONTEXT_LEN: usize = 17;

/// Manifest 声明的命令列表。
static COMMANDS: [u32; 1] = [INPUT_COMMAND];
/// 懒构造的 manifest。
static MANIFEST: OnceLock<PluginManifest> = OnceLock::new();
/// 宿主回调表；由 `specter_plugin_init` 设置，shutdown 清除。
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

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

/// 解析宿主上下文头并注入一批输入；错误返回 `PLUGIN_STATUS_*`。
fn handle_input_envelope(data: &[u8]) -> Result<(), u32> {
    if data.len() < INPUT_CONTEXT_LEN {
        return Err(PLUGIN_STATUS_INVALID_ARGUMENT);
    }
    let rect = if data[0] != 0 {
        let read_i32 = |offset: usize| -> i32 {
            i32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
        };
        Some((read_i32(1), read_i32(5), read_i32(9), read_i32(13)))
    } else {
        None
    };
    let payload = &data[INPUT_CONTEXT_LEN..];
    let batch =
        red_cell_common::input::decode(payload).map_err(|_| PLUGIN_STATUS_INVALID_ARGUMENT)?;
    input::apply(&batch, rect).map_err(|_| PLUGIN_STATUS_FAILED)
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
        if unsafe { register(INPUT_COMMAND) } != 0 {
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

/// 处理一条普通 `CommandInput` 任务（无显示器上下文，直接按默认坐标注入）。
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
    if command_id != INPUT_COMMAND {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    // SAFETY: 调用方保证 payload 可读 payload_len 字节。
    let request = if payload_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(payload, payload_len) }
    };
    let batch = match red_cell_common::input::decode(request) {
        Ok(batch) => batch,
        Err(_) => return PLUGIN_STATUS_INVALID_ARGUMENT,
    };
    match input::apply(&batch, None) {
        Ok(()) => emit_output(&[], out_data, out_len),
        Err(_) => PLUGIN_STATUS_FAILED,
    }
}

/// 处理一条 KCP 实时下行消息：仅接受通道 2600；成功时不回包。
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
    if channel != INPUT_CHANNEL {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    // SAFETY: 调用方保证 data 可读 len 字节。
    let request = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, len) } };
    match handle_input_envelope(request) {
        Ok(()) => emit_output(&[], out_data, out_len),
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
    fn short_or_malformed_envelope_is_rejected() {
        assert_eq!(handle_input_envelope(&[0u8; 16]), Err(PLUGIN_STATUS_INVALID_ARGUMENT));
        let mut envelope = vec![0u8; INPUT_CONTEXT_LEN];
        envelope.extend_from_slice(&[0u8; 3]);
        assert_eq!(handle_input_envelope(&envelope), Err(PLUGIN_STATUS_INVALID_ARGUMENT));
    }
}
