//! Fresh-KnownDlls ntdll baseline and hook detection (WS-F4 step 1).
//!
//! Maps `\KnownDlls\ntdll.dll` read-only via `NtOpenSection` / `NtMapViewOfSection`
//! and compares selected NT stub prologues against the in-process ntdll. This
//! gives an operator/EDR-measurable baseline of user-mode hook drift without
//! changing the active indirect-syscall path (which remains stable).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::System::Memory::{NtMapViewOfSection, NtOpenSection, NtUnmapViewOfSection};
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS, UNICODE_STRING};
use windows_sys::Win32::System::Memory::{
    MEM_MAPPED, PAGE_READONLY, SECTION_MAP_READ, SECTION_QUERY,
};

use crate::dynapi;
use crate::strhash::fnv1a64 as hash_name;

/// `\KnownDlls\ntdll.dll` as UTF-16LE bytes (including NUL terminator).
const KNOWN_DLLS_NTDLL: &[u16] = &[
    b'\\' as u16,
    b'K' as u16,
    b'n' as u16,
    b'o' as u16,
    b'w' as u16,
    b'n' as u16,
    b'D' as u16,
    b'l' as u16,
    b'l' as u16,
    b's' as u16,
    b'\\' as u16,
    b'n' as u16,
    b't' as u16,
    b'd' as u16,
    b'l' as u16,
    b'l' as u16,
    b'.' as u16,
    b'd' as u16,
    b'l' as u16,
    b'l' as u16,
    0,
];
/// NT stub prologue `mov r10, rcx; mov eax, imm32` prefix.
const STUB_PREFIX: [u8; 4] = [0x4C, 0x8B, 0xD1, 0xB8];
/// Maximum stub scan distance in bytes.
const STUB_SCAN_RANGE: usize = 0x1E;
/// Maximum number of NT functions reported in the baseline.
const MAX_REPORTED_FUNCTIONS: usize = 16;
/// Object attributes case-insensitive flag.
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
/// Disposition value for `NtMapViewOfSection` (ViewShare = 1).
const VIEW_SHARE: windows_sys::Wdk::System::Memory::SECTION_INHERIT =
    windows_sys::Wdk::System::Memory::ViewShare;
/// Current-process pseudo-handle (`NtCurrentProcess()` = -1 as pointer).
const CURRENT_PROCESS: HANDLE = usize::MAX as *mut c_void;

/// A clean KnownDlls mapping held for the process lifetime.
pub struct FreshNtdll {
    /// Base address of the mapped read-only section view.
    base: *const u8,
    /// View size in bytes (retained for diagnostics).
    #[allow(dead_code)]
    size: usize,
    /// Section handle.
    section: HANDLE,
}

// SAFETY: the mapping is read-only and immutable for the process lifetime.
unsafe impl Send for FreshNtdll {}
unsafe impl Sync for FreshNtdll {}

impl Drop for FreshNtdll {
    fn drop(&mut self) {
        // SAFETY: base comes from NtMapViewOfSection on this process.
        unsafe {
            NtUnmapViewOfSection(CURRENT_PROCESS, self.base as *const c_void);
        }
        // SAFETY: section handle is owned by this struct.
        crate::syscall::nt_close(self.section as isize);
    }
}

/// Cached clean mapping; `None` means KnownDlls mapping unavailable.
static FRESH: OnceLock<Option<FreshNtdll>> = OnceLock::new();

/// Try to map the clean KnownDlls ntdll image once.
#[must_use]
pub fn fresh() -> Option<&'static FreshNtdll> {
    FRESH.get_or_init(map_fresh_ntdll).as_ref()
}

/// Return the base address of the clean ntdll mapping, if available.
#[must_use]
pub fn fresh_base() -> Option<*const u8> {
    fresh().map(|image| image.base)
}

/// Resolve an NT stub SSN from the clean KnownDlls ntdll image.
///
/// Used by syscall resolution even when the live ntdll `.text` is hooked:
/// KnownDlls is an immutable on-disk-backed section so the prologue carries
/// the authoritative service number.
#[must_use]
pub fn fresh_ssn(function_hash: u64) -> Option<u16> {
    let image = fresh()?;
    let rva = export_rva(image.base, function_hash)?;
    // SAFETY: rva is from the clean mapped KnownDlls image.
    stub_ssn(unsafe { image.base.add(rva as usize) })
}

/// Resolve an indirect `syscall` (0F 05) gadget address from the clean
/// KnownDlls ntdll image, preferring `NtAddBootEntry` as a low-interest stub.
#[must_use]
pub fn fresh_syscall_gadget() -> Option<u64> {
    const H_NT_ADD_BOOT_ENTRY: u64 = hash_name(b"NtAddBootEntry");
    let image = fresh()?;
    // SAFETY: image.base is a valid mapped KnownDlls section for this process lifetime.
    unsafe {
        if let Some(addr) = syscall_instruction(image.base, H_NT_ADD_BOOT_ENTRY) {
            return Some(addr);
        }
        // Fallback: any clean Nt* stub carries a `syscall` instruction.
        let e_lfanew = *(image.base.add(0x3C) as *const u32) as usize;
        let nt = image.base.add(e_lfanew);
        let export_rva = *(nt.add(0x88) as *const u32) as usize;
        if export_rva == 0 {
            return None;
        }
        let exp_dir = image.base.add(export_rva);
        let n_names = *(exp_dir.add(24) as *const u32) as usize;
        let names = *(exp_dir.add(32) as *const u32) as usize;
        let funcs = *(exp_dir.add(28) as *const u32) as usize;
        let ords = *(exp_dir.add(36) as *const u32) as usize;
        let names_table = image.base.add(names) as *const u32;
        let ords_table = image.base.add(ords) as *const u16;
        let funcs_table = image.base.add(funcs) as *const u32;
        for index in 0..n_names.min(0x10000) {
            let name_rva = *(names_table.add(index)) as usize;
            let name_ptr = image.base.add(name_rva);
            let mut len = 0usize;
            while len < 128 && *name_ptr.add(len) != 0 {
                len += 1;
            }
            if len >= 2 && std::slice::from_raw_parts(name_ptr, 2) == b"Nt" {
                let ordinal = *(ords_table.add(index)) as usize;
                let rva = *(funcs_table.add(ordinal)) as usize;
                if let Some(addr) = find_syscall_in_clean(image.base.add(rva)) {
                    return Some(addr);
                }
            }
        }
    }
    None
}

/// Find `0F 05` inside a clean NT stub.
unsafe fn find_syscall_in_clean(pointer: *const u8) -> Option<u64> {
    unsafe {
        for offset in 0..STUB_SCAN_RANGE {
            let current = pointer.add(offset);
            if *current == 0xC3 {
                break;
            }
            if std::ptr::read_unaligned(current as *const u16) == 0x050F {
                return Some(current as u64);
            }
        }
    }
    None
}

/// Find `0F 05` in a specific KnownDlls export by name hash.
unsafe fn syscall_instruction(base: *const u8, function_hash: u64) -> Option<u64> {
    let rva = export_rva(base, function_hash)?;
    // SAFETY: rva is from the clean mapped KnownDlls image.
    unsafe { find_syscall_in_clean(base.add(rva as usize)) }
}

/// Result of comparing one NT export against the clean KnownDlls copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookState {
    /// Prologue matches KnownDlls.
    Clean,
    /// Prologue differs from KnownDlls (user-mode hook).
    Hooked,
    /// Export could not be resolved in one of the two images.
    Missing,
}

/// Compare a single NT export's stub prologue against the clean image.
#[must_use]
pub fn compare_export(function_hash: u64) -> HookState {
    let Some(fresh) = fresh() else {
        return HookState::Missing;
    };
    let Some(live_base) = dynapi::module_base(dynapi::Module::Ntdll) else {
        return HookState::Missing;
    };
    let (Some(live_rva), Some(fresh_rva)) =
        (export_rva(live_base, function_hash), export_rva(fresh.base, function_hash))
    else {
        return HookState::Missing;
    };
    let live_prologue = stub_ssn(unsafe { live_base.add(live_rva as usize) });
    let fresh_prologue = stub_ssn(unsafe { fresh.base.add(fresh_rva as usize) });
    match (live_prologue, fresh_prologue) {
        (Some(live), Some(clean)) if live == clean => HookState::Clean,
        (Some(_), Some(_)) => HookState::Hooked,
        _ => HookState::Missing,
    }
}

/// Summarize hook state for a caller-chosen subset of NT export hashes.
#[must_use]
pub fn hook_summary(function_hashes: &[u64]) -> (usize, usize, usize) {
    let mut clean = 0;
    let mut hooked = 0;
    let mut missing = 0;
    for hash in function_hashes.iter().take(MAX_REPORTED_FUNCTIONS) {
        match compare_export(*hash) {
            HookState::Clean => clean += 1,
            HookState::Hooked => hooked += 1,
            HookState::Missing => missing += 1,
        }
    }
    (clean, hooked, missing)
}

/// FNV-1a hashes of the 16 NT exports Specter relies on for direct syscalls.
///
/// Named literals are compile-time folded so they do not appear as plain strings
/// in the release image.
#[cfg(windows)]
#[must_use]
pub fn monitored_export_hashes() -> [u64; 16] {
    use crate::strhash::fnv1a64 as hash_name;

    [
        hash_name(b"NtAllocateVirtualMemory"),
        hash_name(b"NtWriteVirtualMemory"),
        hash_name(b"NtReadVirtualMemory"),
        hash_name(b"NtFreeVirtualMemory"),
        hash_name(b"NtProtectVirtualMemory"),
        hash_name(b"NtCreateThreadEx"),
        hash_name(b"NtOpenProcess"),
        hash_name(b"NtOpenThread"),
        hash_name(b"NtTerminateProcess"),
        hash_name(b"NtTerminateThread"),
        hash_name(b"NtQueueApcThread"),
        hash_name(b"NtSuspendThread"),
        hash_name(b"NtResumeThread"),
        hash_name(b"NtWaitForSingleObject"),
        hash_name(b"NtQueryInformationProcess"),
        hash_name(b"NtClose"),
    ]
}

/// Read-only diagnostic report: `(clean, hooked, missing)` for the monitored
/// NT exports compared against `\KnownDlls\ntdll.dll`.
#[cfg(windows)]
#[must_use]
pub fn monitored_hook_summary() -> (usize, usize, usize) {
    hook_summary(&monitored_export_hashes())
}

/// Resolve the SSN from the byte 4..6 of the NT stub if its prologue matches.
fn stub_ssn(pointer: *const u8) -> Option<u16> {
    // SAFETY: pointer is a mapped NT export in ntdll within the scanned range.
    unsafe {
        for offset in 0..STUB_SCAN_RANGE {
            let current = pointer.add(offset);
            if *current == 0xC3 {
                break;
            }
            if std::slice::from_raw_parts(current, 4) == STUB_PREFIX {
                return Some(u16::from_le_bytes([*current.add(4), *current.add(5)]));
            }
        }
    }
    None
}

/// Walk a mapped PE image's export directory to find the RVA for `function_hash`.
fn export_rva(base: *const u8, function_hash: u64) -> Option<u32> {
    // SAFETY: base is a mapped PE image (either live ntdll or KnownDlls view).
    unsafe {
        if *(base as *const u16) != 0x5A4D {
            return None;
        }
        let e_lfanew = *(base.add(0x3C) as *const u32) as usize;
        let nt = base.add(e_lfanew);
        if *(nt as *const u32) != 0x0000_4550 {
            return None;
        }
        let export_rva = *(nt.add(0x88) as *const u32) as usize;
        if export_rva == 0 {
            return None;
        }
        let exp_dir = base.add(export_rva);
        let n_names = *(exp_dir.add(24) as *const u32) as usize;
        let funcs = *(exp_dir.add(28) as *const u32) as usize;
        let names = *(exp_dir.add(32) as *const u32) as usize;
        let ords = *(exp_dir.add(36) as *const u32) as usize;
        let names_table = base.add(names) as *const u32;
        let ords_table = base.add(ords) as *const u16;
        let funcs_table = base.add(funcs) as *const u32;
        for index in 0..n_names.min(0x10000) {
            let name_rva = *(names_table.add(index)) as usize;
            let mut len = 0usize;
            let name_ptr = base.add(name_rva);
            while len < 128 && *name_ptr.add(len) != 0 {
                len += 1;
            }
            if hash_name(std::slice::from_raw_parts(name_ptr, len)) == function_hash {
                let ordinal = *(ords_table.add(index)) as usize;
                return Some(*funcs_table.add(ordinal));
            }
        }
    }
    None
}

/// Open `\KnownDlls\ntdll.dll` and map it read-only.
fn map_fresh_ntdll() -> Option<FreshNtdll> {
    let mut object_name = UNICODE_STRING {
        Length: ((KNOWN_DLLS_NTDLL.len() - 1) * 2) as u16,
        MaximumLength: (KNOWN_DLLS_NTDLL.len() * 2) as u16,
        Buffer: KNOWN_DLLS_NTDLL.as_ptr() as *mut u16,
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: ptr::null_mut(),
        ObjectName: &mut object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut section: HANDLE = ptr::null_mut();
    // SAFETY: object_name/attributes are valid stack structs; section is an output handle.
    let status: NTSTATUS =
        unsafe { NtOpenSection(&mut section, SECTION_QUERY | SECTION_MAP_READ, &attributes) };
    if status < 0 || section.is_null() {
        return None;
    }
    let mut base: *mut c_void = ptr::null_mut();
    let mut view_size: usize = 0;
    let mut section_offset: i64 = 0;
    // SAFETY: section is valid; current process pseudo-handle is -1 (usize::MAX).
    let status: NTSTATUS = unsafe {
        NtMapViewOfSection(
            section,
            CURRENT_PROCESS,
            &mut base,
            0,
            0,
            &mut section_offset,
            &mut view_size,
            VIEW_SHARE,
            MEM_MAPPED,
            PAGE_READONLY,
        )
    };
    if status < 0 || base.is_null() || view_size == 0 {
        // SAFETY: section handle is owned by this function on failure.
        crate::syscall::nt_close(section as isize);
        return None;
    }
    Some(FreshNtdll { base: base as *const u8, size: view_size, section })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_dlls_mapping_is_available_on_windows() {
        let image = fresh().expect("KnownDlls ntdll must be mappable on Windows");
        assert!(image.size > 0x1000);
        assert_eq!(unsafe { *(image.base as *const u16) }, 0x5A4D);
    }

    #[test]
    fn ntdll_exports_can_be_compared() {
        const H_ALLOCATE: u64 = hash_name(b"NtAllocateVirtualMemory");
        const H_CLOSE: u64 = hash_name(b"NtClose");
        let summary = hook_summary(&[H_ALLOCATE, H_CLOSE]);
        assert_eq!(summary.0 + summary.1 + summary.2, 2);
    }

    #[test]
    fn clean_ssns_are_resolvable() {
        const H_ALLOCATE: u64 = hash_name(b"NtAllocateVirtualMemory");
        const H_CLOSE: u64 = hash_name(b"NtClose");
        assert!(fresh_ssn(H_ALLOCATE).is_some());
        assert!(fresh_ssn(H_CLOSE).is_some());
    }

    #[test]
    fn clean_syscall_gadget_is_resolvable() {
        assert!(fresh_syscall_gadget().is_some());
    }
}
