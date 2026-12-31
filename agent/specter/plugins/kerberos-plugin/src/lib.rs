//! Kerberos plugin DLL entrypoints for the Specter plugin host.

#![allow(unsafe_code)]

mod commands;
mod kerberos;
mod wire;

use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use red_cell_common::demon::DemonCommand;
use specter_plugin_api::{
    HostApi, PLUGIN_ABI_VERSION, PLUGIN_ARCH_X64, PLUGIN_STATUS_FAILED,
    PLUGIN_STATUS_INVALID_ARGUMENT, PLUGIN_STATUS_OK, PLUGIN_STATUS_UNSUPPORTED, PluginManifest,
};

/// The only outer command this pilot plugin implements.
const KERBEROS_COMMAND: u32 = DemonCommand::CommandKerberos as u32;
/// Plugin name; must match the master asset slot.
const PLUGIN_NAME: &[u8] = b"kerberos";
/// Plugin implementation version.
const PLUGIN_VERSION: u32 = 1;
/// Commands advertised in the manifest.
static COMMANDS: [u32; 1] = [KERBEROS_COMMAND];

/// Manifest returned to the host; addresses point at immutable static data.
static MANIFEST: OnceLock<PluginManifest> = OnceLock::new();

/// Host callback table; set by `specter_plugin_init`, cleared by shutdown.
static HOST: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

/// Copy plugin output into memory allocated by the host.
fn emit_output(bytes: &[u8], out_data: *mut *mut u8, out_len: *mut usize) -> u32 {
    if out_data.is_null() || out_len.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: the host passed non-null out pointers for this call.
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
    // SAFETY: host points at the host-owned static HostApi for this plugin lifetime.
    let alloc = unsafe { (*host).alloc };
    let Some(alloc) = alloc else {
        return PLUGIN_STATUS_FAILED;
    };
    // SAFETY: alloc is the host allocator supplied via HostApi.
    let buffer = unsafe { alloc(bytes.len()) };
    if buffer.is_null() {
        return PLUGIN_STATUS_FAILED;
    }
    // SAFETY: buffer has bytes.len() writable bytes; source and destination do not overlap.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
        *out_data = buffer;
        *out_len = bytes.len();
    }
    PLUGIN_STATUS_OK
}

/// Initialize the plugin and validate the host ABI.
///
/// # Safety
/// `host` must point to a valid `HostApi` for the lifetime of the plugin.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn specter_plugin_init(host: *const HostApi) -> u32 {
    if host.is_null() {
        return PLUGIN_STATUS_INVALID_ARGUMENT;
    }
    // SAFETY: non-null host pointer is validated below before field access.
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
        // SAFETY: register is a host callback in the validated HostApi.
        if unsafe { register(KERBEROS_COMMAND) } != 0 {
            HOST.store(ptr::null_mut(), Ordering::Release);
            return PLUGIN_STATUS_FAILED;
        }
    }
    PLUGIN_STATUS_OK
}

/// Return the lazily built manifest (addresses are only known at runtime).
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

/// Return the static plugin manifest.
#[unsafe(no_mangle)]
pub extern "C" fn specter_plugin_manifest() -> *const PluginManifest {
    manifest()
}

/// Handle one command and return a host-allocated response buffer.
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
    if command_id != KERBEROS_COMMAND {
        return PLUGIN_STATUS_UNSUPPORTED;
    }
    // SAFETY: caller guarantees payload is readable for payload_len bytes.
    let request = if payload_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(payload, payload_len) }
    };
    match commands::handle_kerberos(request) {
        Ok(bytes) => emit_output(&bytes, out_data, out_len),
        Err(message) => {
            let status = emit_output(message.as_bytes(), out_data, out_len);
            if status == PLUGIN_STATUS_OK { PLUGIN_STATUS_FAILED } else { status }
        }
    }
}

/// Stop accepting calls; the host unloads the library afterwards.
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
        assert_eq!(manifest.commands, COMMANDS.as_ptr() as usize);
    }
}
