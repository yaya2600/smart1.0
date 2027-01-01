//! uwd-backed stack-spoofed NT memory syscalls (WS-F2).
//!
//! Uses [`uwd::syscall!`] for high-frequency NT memory operations so the
//! indirect `syscall` executes with a synthetic legitimately-unwound call
//! stack. On any uwd setup error the wrapper falls back to Specter's existing
//! direct `sys_invoke_N` path using the already resolved `SyscallEntry`.

#![allow(unsafe_code)]

use std::ffi::c_void;

use uwd::AsPointer;

use super::SyscallEntry;
use super::invoke::{sys_invoke_4, sys_invoke_5, sys_invoke_6, sys_set_config};

/// `NtAllocateVirtualMemory` with uwd-spoofed call stack.
pub(super) fn nt_allocate_virtual_memory(
    entry: &SyscallEntry,
    process: isize,
    base_address: *mut *mut c_void,
    zero_bits: usize,
    region_size: *mut usize,
    alloc_type: u32,
    protect: u32,
) -> i32 {
    let mut base = unsafe { base_address.read() } as usize;
    let mut region = unsafe { region_size.read() };
    match uwd::syscall!(
        "NtAllocateVirtualMemory",
        process,
        AsPointer::as_ptr_mut(&mut base),
        zero_bits,
        AsPointer::as_ptr_mut(&mut region),
        alloc_type as usize,
        protect as usize
    ) {
        Ok(status) => {
            unsafe {
                *base_address = base as *mut c_void;
                *region_size = region;
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_6 expects the Win64 ABI with 6 arguments.
            unsafe {
                sys_invoke_6(
                    process as usize,
                    base_address as usize,
                    zero_bits,
                    region_size as usize,
                    alloc_type as usize,
                    protect as usize,
                )
            }
        }
    }
}

/// `NtWriteVirtualMemory` with uwd-spoofed call stack.
pub(super) fn nt_write_virtual_memory(
    entry: &SyscallEntry,
    process: isize,
    base_address: *const c_void,
    buffer: *const c_void,
    bytes_to_write: usize,
    bytes_written: *mut usize,
) -> i32 {
    let mut written = 0usize;
    match uwd::syscall!(
        "NtWriteVirtualMemory",
        process,
        base_address as usize,
        buffer as usize,
        bytes_to_write,
        AsPointer::as_ptr_mut(&mut written)
    ) {
        Ok(status) => {
            if !bytes_written.is_null() {
                unsafe { *bytes_written = written };
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_5 expects the Win64 ABI with 5 arguments.
            unsafe {
                sys_invoke_5(
                    process as usize,
                    base_address as usize,
                    buffer as usize,
                    bytes_to_write,
                    bytes_written as usize,
                )
            }
        }
    }
}

/// `NtFreeVirtualMemory` with uwd-spoofed call stack.
pub(super) fn nt_free_virtual_memory(
    entry: &SyscallEntry,
    process: isize,
    base_address: *mut *mut c_void,
    region_size: *mut usize,
    free_type: u32,
) -> i32 {
    let mut base = unsafe { base_address.read() } as usize;
    let mut region = unsafe { region_size.read() };
    match uwd::syscall!(
        "NtFreeVirtualMemory",
        process,
        AsPointer::as_ptr_mut(&mut base),
        AsPointer::as_ptr_mut(&mut region),
        free_type as usize
    ) {
        Ok(status) => {
            unsafe {
                *base_address = base as *mut c_void;
                *region_size = region;
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_4 expects the Win64 ABI with 4 arguments.
            unsafe {
                sys_invoke_4(
                    process as usize,
                    base_address as usize,
                    region_size as usize,
                    free_type as usize,
                )
            }
        }
    }
}

/// `NtProtectVirtualMemory` with uwd-spoofed call stack.
pub(super) fn nt_protect_virtual_memory(
    entry: &SyscallEntry,
    process: isize,
    base_address: *mut *mut c_void,
    region_size: *mut usize,
    new_protect: u32,
    old_protect: *mut u32,
) -> i32 {
    let mut base = unsafe { base_address.read() } as usize;
    let mut region = unsafe { region_size.read() };
    let mut old = 0usize;
    match uwd::syscall!(
        "NtProtectVirtualMemory",
        process,
        AsPointer::as_ptr_mut(&mut base),
        AsPointer::as_ptr_mut(&mut region),
        new_protect as usize,
        AsPointer::as_ptr_mut(&mut old)
    ) {
        Ok(status) => {
            unsafe {
                *base_address = base as *mut c_void;
                *region_size = region;
                if !old_protect.is_null() {
                    *old_protect = old as u32;
                }
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_5 expects the Win64 ABI with 5 arguments.
            unsafe {
                sys_invoke_5(
                    process as usize,
                    base_address as usize,
                    region_size as usize,
                    new_protect as usize,
                    old_protect as usize,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    #[test]
    fn uwd_spoofed_memory_syscall_roundtrip() {
        let tbl = match super::super::table() {
            Some(t) => t,
            None => return,
        };
        let allocate = super::super::invoke::get_entry(&tbl.nt_allocate_virtual_memory)
            .expect("allocate entry");
        let protect =
            super::super::invoke::get_entry(&tbl.nt_protect_virtual_memory).expect("protect entry");
        let free =
            super::super::invoke::get_entry(&tbl.nt_free_virtual_memory).expect("free entry");

        let mut base: *mut c_void = ptr::null_mut();
        let mut region = 0x1000usize;
        const MEM_COMMIT_RESERVE: u32 = 0x3000;
        const PAGE_READWRITE: u32 = 0x04;
        const PAGE_READONLY: u32 = 0x02;
        const MEM_RELEASE: u32 = 0x8000;
        let status = nt_allocate_virtual_memory(
            allocate,
            -1,
            &mut base,
            0,
            &mut region,
            MEM_COMMIT_RESERVE,
            PAGE_READWRITE,
        );
        assert_eq!(status, 0, "uwd NtAllocateVirtualMemory failed");
        assert!(!base.is_null());

        let mut r = 0x1000usize;
        let mut old = 0u32;
        let status =
            nt_protect_virtual_memory(protect, -1, &mut base, &mut r, PAGE_READONLY, &mut old);
        assert_eq!(status, 0, "uwd NtProtectVirtualMemory failed");

        let mut r = 0usize;
        let status = nt_free_virtual_memory(free, -1, &mut base, &mut r, MEM_RELEASE);
        assert_eq!(status, 0, "uwd NtFreeVirtualMemory failed");
    }
}
