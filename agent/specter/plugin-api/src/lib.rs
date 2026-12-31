//! Versioned C ABI shared by the Specter plugin host and plugin DLLs.
//!
//! The host owns all allocations passed across the boundary; plugins use the
//! `HostApi` callbacks for memory and reporting, then return an owned response
//! buffer that the host copies and frees. No Rust ABI crosses the DLL boundary.

#![no_std]

/// Current plugin ABI version.
pub const PLUGIN_ABI_VERSION: u32 = 1;
/// x86-64 COFF machine value used in plugin manifests.
pub const PLUGIN_ARCH_X64: u32 = 0x8664;

/// Plugin call completed normally.
pub const PLUGIN_STATUS_OK: u32 = 0;
/// Bad arguments from the host.
pub const PLUGIN_STATUS_INVALID_ARGUMENT: u32 = 1;
/// The plugin does not implement the requested command.
pub const PLUGIN_STATUS_UNSUPPORTED: u32 = 2;
/// Plugin-side operation failed.
pub const PLUGIN_STATUS_FAILED: u32 = 3;

/// `HostApi::alloc` callback type.
pub type HostAllocFn = unsafe extern "C" fn(usize) -> *mut u8;
/// `HostApi::free` callback type.
pub type HostFreeFn = unsafe extern "C" fn(*mut u8, usize);
/// `HostApi::log` callback type; level 0=debug, 1=info, 2=warn, 3=error.
pub type HostLogFn = unsafe extern "C" fn(u32, *const u8, usize);
/// `HostApi::sleep_ms` callback type.
pub type HostSleepFn = unsafe extern "C" fn(u32);
/// `HostApi::register_command` callback type.
pub type HostRegisterCommandFn = unsafe extern "C" fn(u32) -> i32;
/// `HostApi::emit_chunk` callback type.
pub type HostEmitChunkFn = unsafe extern "C" fn(u32, *const u8, usize) -> i32;

/// Host-provided function table. The pointer is valid for the plugin lifetime.
#[repr(C)]
pub struct HostApi {
    /// ABI version; must equal [`PLUGIN_ABI_VERSION`].
    pub version: u32,
    /// Size of this struct in bytes; allows compatible field additions.
    pub size: u32,
    /// Allocate `size` bytes from the host global allocator.
    pub alloc: Option<HostAllocFn>,
    /// Free memory returned by [`HostApi::alloc`].
    pub free: Option<HostFreeFn>,
    /// Emit a log line; message is UTF-8 and not NUL-terminated.
    pub log: Option<HostLogFn>,
    /// Cooperative sleep in milliseconds.
    pub sleep_ms: Option<HostSleepFn>,
    /// Register an outer command id handled by this plugin.
    pub register_command: Option<HostRegisterCommandFn>,
    /// Emit one response chunk for a command.
    pub emit_chunk: Option<HostEmitChunkFn>,
}

/// Plugin metadata exported via `specter_plugin_manifest`.
#[repr(C)]
pub struct PluginManifest {
    /// Must equal [`PLUGIN_ABI_VERSION`].
    pub abi_version: u32,
    /// UTF-8 plugin name (not NUL-terminated), stored as an address for C ABI.
    pub name: usize,
    /// Length of `name` in bytes.
    pub name_len: u32,
    /// Plugin-defined version.
    pub version: u32,
    /// Target architecture; x64 plugins use [`PLUGIN_ARCH_X64`].
    pub arch: u32,
    /// Supported outer command ids, stored as an address for C ABI.
    pub commands: usize,
    /// Number of elements in `commands`.
    pub command_count: u32,
}

/// `specter_plugin_init` signature.
pub type PluginInitFn = unsafe extern "C" fn(*const HostApi) -> u32;
/// `specter_plugin_handle` signature.
pub type PluginHandleFn = unsafe extern "C" fn(
    command_id: u32,
    payload: *const u8,
    payload_len: usize,
    out_data: *mut *mut u8,
    out_len: *mut usize,
) -> u32;
/// `specter_plugin_shutdown` signature.
pub type PluginShutdownFn = unsafe extern "C" fn() -> u32;
/// `specter_plugin_manifest` signature.
pub type PluginManifestFn = unsafe extern "C" fn() -> *const PluginManifest;

/// Exported symbol names (NUL-terminated for `GetProcAddress`).
pub const EXPORT_INIT: &[u8] = b"specter_plugin_init\0";
/// Exported symbol name for command dispatch.
pub const EXPORT_HANDLE: &[u8] = b"specter_plugin_handle\0";
/// Exported symbol name for shutdown.
pub const EXPORT_SHUTDOWN: &[u8] = b"specter_plugin_shutdown\0";
/// Exported symbol name for the manifest.
pub const EXPORT_MANIFEST: &[u8] = b"specter_plugin_manifest\0";
