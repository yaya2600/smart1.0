//! U4 pilot screen capture/encode plugin DLL entrypoints.
//!
//! The host owns transport, UDP/KCP, scheduling and lifecycle; this plugin
//! only creates a `ScreenStreamer` on demand and returns encoded `ScreenFrame`
//! bytes via `CommandNet` subcommands 20/21/22.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use red_cell_common::demon::DemonCommand;
#[cfg(windows)]
use red_cell_common::demon::ScreenFrame;
#[cfg(windows)]
use specter::screen::stream::ScreenStreamer;
use specter_plugin_api::{
    HostApi, PLUGIN_ABI_VERSION, PLUGIN_ARCH_X64, PLUGIN_STATUS_FAILED,
    PLUGIN_STATUS_INVALID_ARGUMENT, PLUGIN_STATUS_OK, PLUGIN_STATUS_UNSUPPORTED, PluginManifest,
};

const NET_COMMAND: u32 = DemonCommand::CommandNet as u32;
const PLUGIN_NAME: &[u8] = b"screen-capture";
const PLUGIN_VERSION: u32 = 1;
const COMMANDS: [u32; 1] = [NET_COMMAND];

/// Control subcommands carried by `CommandNet`.
const STREAM_INIT: u32 = 20;
const STREAM_PUMP: u32 = 21;
const STREAM_STOP: u32 = 22;

/// Guardrails for untrusted host arguments.
const MAX_FPS: u32 = 120;
const MAX_HEIGHT: u32 = 4320;
const MAX_MONITOR: u32 = 15;
const MAX_FRAMES_PER_PUMP: usize = 8;

static MANIFEST: OnceLock<PluginManifest> = OnceLock::new();
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

#[cfg(windows)]
struct LocalStreamer(#[cfg(windows)] ScreenStreamer);

/// SAFETY: all calls to this plugin are serialized by the host's plugin mutex;
/// LocalStreamer's COM objects are never shared across threads.
unsafe impl Sync for LocalStreamer {}
unsafe impl Send for LocalStreamer {}

#[cfg(windows)]
static STREAMER: OnceLock<Mutex<Option<LocalStreamer>>> = OnceLock::new();

#[cfg(windows)]
fn streamer_slot() -> &'static Mutex<Option<LocalStreamer>> {
    STREAMER.get_or_init(|| Mutex::new(None))
}

#[cfg(not(windows))]
fn streamer_slot() -> &'static Mutex<Option<()>> {
    static STREAMER: OnceLock<Mutex<Option<()>>> = OnceLock::new();
    STREAMER.get_or_init(|| Mutex::new(None))
}

fn parse_u32(buf: &[u8], offset: &mut usize) -> Option<u32> {
    let end = (*offset).checked_add(4)?;
    let bytes = buf.get(*offset..end)?;
    *offset = end;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn write_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn emit_output(bytes: &[u8], out_data: *mut *mut u8, out_len: *mut usize) -> u32 {
    if out_data.is_null() || out_len.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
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
    let Some(alloc) = (unsafe { (*host).alloc }) else {
        return PLUGIN_STATUS_FAILED;
    };
    let buffer = unsafe { alloc(bytes.len()) };
    if buffer.is_null() {
        return PLUGIN_STATUS_FAILED;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        *out_data = buffer;
        *out_len = bytes.len();
    }
    PLUGIN_STATUS_OK
}

fn status_error(message: &str, out_data: *mut *mut u8, out_len: *mut usize) -> u32 {
    let status = emit_output(message.as_bytes(), out_data, out_len);
    if status == PLUGIN_STATUS_OK { PLUGIN_STATUS_FAILED } else { status }
}

#[cfg(windows)]
fn handle_init(request: &[u8]) -> Result<Vec<u8>, String> {
    let mut offset = 0;
    let _width_hint = parse_u32(request, &mut offset).ok_or("missing width_hint")?;
    let max_height = parse_u32(request, &mut offset).ok_or("missing max_height")?;
    let monitor = parse_u32(request, &mut offset).ok_or("missing monitor")?;
    let fps = parse_u32(request, &mut offset).ok_or("missing fps")?;
    if max_height > MAX_HEIGHT || monitor > MAX_MONITOR || fps == 0 || fps > MAX_FPS {
        return Err("screen-capture init arguments out of range".into());
    }
    let mut streamer =
        streamer_slot().lock().map_err(|_| "screen-capture mutex poisoned".to_string())?;
    if streamer.is_none() {
        let monitor = u8::try_from(monitor).map_err(|_| "monitor out of range".to_string())?;
        *streamer = Some(LocalStreamer(
            ScreenStreamer::new_with_monitor(fps, Some(max_height), monitor)
                .map_err(|error| format!("ScreenStreamer::new_with_monitor failed: {error}"))?,
        ));
    }
    let active = &streamer.as_ref().expect("streamer initialized").0;
    let mut response = Vec::new();
    write_u32(&mut response, STREAM_INIT);
    write_u32(&mut response, active.width());
    write_u32(&mut response, active.height());
    Ok(response)
}

#[cfg(windows)]
fn handle_pump() -> Result<Vec<u8>, String> {
    let mut streamer =
        streamer_slot().lock().map_err(|_| "screen-capture mutex poisoned".to_string())?;
    let Some(active) = streamer.as_mut().map(|item| &mut item.0) else {
        return Err("screen-capture streamer is not initialized".into());
    };
    let frames = active.pump(16).map_err(|error| format!("screen-capture pump failed: {error}"))?;
    let frames: Vec<ScreenFrame> = frames.into_iter().take(MAX_FRAMES_PER_PUMP).collect();
    let mut response = Vec::new();
    write_u32(&mut response, STREAM_PUMP);
    write_u32(&mut response, frames.len() as u32);
    for frame in &frames {
        let encoded =
            frame.encode().map_err(|error| format!("ScreenFrame encode failed: {error}"))?;
        response.extend_from_slice(&encoded);
    }
    Ok(response)
}

#[cfg(windows)]
fn handle_stop() -> Result<Vec<u8>, String> {
    let mut streamer =
        streamer_slot().lock().map_err(|_| "screen-capture mutex poisoned".to_string())?;
    streamer.take();
    Ok(Vec::new())
}

#[cfg(not(windows))]
fn handle_init(_request: &[u8]) -> Result<Vec<u8>, String> {
    Err("screen-capture is Windows-only".into())
}

#[cfg(not(windows))]
fn handle_pump() -> Result<Vec<u8>, String> {
    Err("screen-capture is Windows-only".into())
}

#[cfg(not(windows))]
fn handle_stop() -> Result<Vec<u8>, String> {
    Err("screen-capture is Windows-only".into())
}

/// Initialize the plugin and validate the host ABI.
///
/// # Safety
/// `host` must point to a valid `HostApi` for the plugin lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn specter_plugin_init(host: *const HostApi) -> u32 {
    if host.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    let api = unsafe { &*host };
    if api.version != PLUGIN_ABI_VERSION
        || (api.size as usize) < std::mem::size_of::<HostApi>()
        || api.alloc.is_none()
        || api.free.is_none()
    {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    HOST.store(host.cast_mut(), Ordering::Release);
    if let Some(register) = api.register_command
        && unsafe { register(NET_COMMAND) } != 0
    {
        HOST.store(ptr::null_mut(), Ordering::Release);
        return PLUGIN_STATUS_FAILED;
    }
    PLUGIN_STATUS_OK
}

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

#[unsafe(no_mangle)]
pub extern "C" fn specter_plugin_manifest() -> *const PluginManifest {
    manifest()
}

/// Handle one `CommandNet` capture control request.
///
/// # Safety
/// `payload` must be readable for `payload_len` bytes when non-null; `out_data`
/// and `out_len` must be valid writable pointers.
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
    if command_id != NET_COMMAND {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    #[cfg(not(windows))]
    {
        let _ = payload;
        let _ = payload_len;
        return status_error("screen-capture is Windows-only", out_data, out_len);
    }
    #[cfg(windows)]
    {
        let request = if payload_len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(payload, payload_len) }
        };
        let mut offset = 0;
        let Some(subcmd) = parse_u32(request, &mut offset) else {
            return status_error("screen-capture request missing subcommand", out_data, out_len);
        };
        let result = match subcmd {
            STREAM_INIT => handle_init(&request[offset..]),
            STREAM_PUMP => handle_pump(),
            STREAM_STOP => handle_stop(),
            _ => return PLUGIN_STATUS_UNSUPPORTED,
        };
        match result {
            Ok(bytes) => {
                let status = emit_output(&bytes, out_data, out_len);
                if status == PLUGIN_STATUS_OK { PLUGIN_STATUS_OK } else { status }
            }
            Err(message) => status_error(&message, out_data, out_len),
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn specter_plugin_shutdown() -> u32 {
    HOST.store(ptr::null_mut(), Ordering::Release);
    #[cfg(windows)]
    if let Ok(mut streamer) = streamer_slot().lock() {
        streamer.take();
    }
    #[cfg(not(windows))]
    if let Ok(mut streamer) = streamer_slot().lock() {
        streamer.take();
    }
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
        assert_eq!(manifest.name_len, PLUGIN_NAME.len() as u32);
        assert_eq!(manifest.command_count, 1);
        // SAFETY: manifest.commands points to command_count u32 values for the
        // lifetime of the plugin DLL.
        let commands = unsafe {
            std::slice::from_raw_parts(
                manifest.commands as *const u32,
                manifest.command_count as usize,
            )
        };
        assert_eq!(commands, COMMANDS);
    }

    #[test]
    fn parse_u32_rejects_short_buffer() {
        let mut offset = 0;
        assert_eq!(parse_u32(&[1, 2, 3], &mut offset), None);
        assert_eq!(offset, 0);
        assert_eq!(parse_u32(&1u32.to_le_bytes(), &mut offset), Some(1));
        assert_eq!(offset, 4);
    }
}
