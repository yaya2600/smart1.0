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
use super::invoke::{sys_invoke_4, sys_invoke_5, sys_invoke_6, sys_invoke_11, sys_set_config};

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

/// `NtReadVirtualMemory` with uwd-spoofed call stack.
pub(super) fn nt_read_virtual_memory(
    entry: &SyscallEntry,
    process: isize,
    base_address: *const c_void,
    buffer: *mut c_void,
    bytes_to_read: usize,
    bytes_read: *mut usize,
) -> i32 {
    let mut read = 0usize;
    match uwd::syscall!(
        "NtReadVirtualMemory",
        process,
        base_address as usize,
        buffer as usize,
        bytes_to_read,
        AsPointer::as_ptr_mut(&mut read)
    ) {
        Ok(status) => {
            if !bytes_read.is_null() {
                unsafe { *bytes_read = read };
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
                    bytes_to_read,
                    bytes_read as usize,
                )
            }
        }
    }
}

/// `NtCreateThreadEx` with uwd-spoofed call stack (11 arguments).
#[allow(clippy::too_many_arguments)]
pub(super) fn nt_create_thread_ex(
    entry: &SyscallEntry,
    thread_handle: *mut isize,
    desired_access: u32,
    object_attributes: *mut c_void,
    process: isize,
    start_routine: *const c_void,
    argument: *const c_void,
    create_flags: u32,
    zero_bits: usize,
    stack_size: usize,
    maximum_stack_size: usize,
    attribute_list: *mut c_void,
) -> i32 {
    let mut handle = 0usize;
    match uwd::syscall!(
        "NtCreateThreadEx",
        AsPointer::as_ptr_mut(&mut handle),
        desired_access as usize,
        object_attributes as usize,
        process as usize,
        start_routine as usize,
        argument as usize,
        create_flags as usize,
        zero_bits,
        stack_size,
        maximum_stack_size,
        attribute_list as usize
    ) {
        Ok(status) => {
            if !thread_handle.is_null() {
                unsafe { *thread_handle = handle as isize };
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_11 expects the Win64 ABI with 11 arguments.
            unsafe {
                sys_invoke_11(
                    thread_handle as usize,
                    desired_access as usize,
                    object_attributes as usize,
                    process as usize,
                    start_routine as usize,
                    argument as usize,
                    create_flags as usize,
                    zero_bits,
                    stack_size,
                    maximum_stack_size,
                    attribute_list as usize,
                )
            }
        }
    }
}

/// `NtOpenProcess` with uwd-spoofed call stack.
pub(super) fn nt_open_process(
    entry: &SyscallEntry,
    process_handle: *mut isize,
    desired_access: u32,
    object_attributes: *mut c_void,
    client_id: *mut c_void,
) -> i32 {
    let mut handle = 0usize;
    match uwd::syscall!(
        "NtOpenProcess",
        AsPointer::as_ptr_mut(&mut handle),
        desired_access as usize,
        object_attributes as usize,
        client_id as usize
    ) {
        Ok(status) => {
            if !process_handle.is_null() {
                unsafe { *process_handle = handle as isize };
            }
            status as i32
        }
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_4 expects the Win64 ABI with 4 arguments.
            unsafe {
                sys_invoke_4(
                    process_handle as usize,
                    desired_access as usize,
                    object_attributes as usize,
                    client_id as usize,
                )
            }
        }
    }
}

/// `NtTerminateProcess` with uwd-spoofed call stack.
pub(super) fn nt_terminate_process(entry: &SyscallEntry, process: isize, exit_status: i32) -> i32 {
    match uwd::syscall!("NtTerminateProcess", process as usize, exit_status as usize) {
        Ok(status) => status as i32,
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_4 expects the Win64 ABI; the 2 trailing words are
            // shadow space for the unused register arguments.
            unsafe { sys_invoke_4(process as usize, exit_status as usize, 0, 0) }
        }
    }
}

/// `NtClose` with uwd-spoofed call stack.
pub(super) fn nt_close(entry: &SyscallEntry, handle: isize) -> i32 {
    match uwd::syscall!("NtClose", handle as usize) {
        Ok(status) => status as i32,
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_4 expects the Win64 ABI; trailing words are shadows.
            unsafe { sys_invoke_4(handle as usize, 0, 0, 0) }
        }
    }
}

/// `NtWaitForSingleObject` with uwd-spoofed call stack.
pub(super) fn nt_wait_for_single_object(
    entry: &SyscallEntry,
    handle: isize,
    alertable: bool,
    timeout: *mut i64,
) -> i32 {
    match uwd::syscall!(
        "NtWaitForSingleObject",
        handle as usize,
        alertable as usize,
        timeout as usize
    ) {
        Ok(status) => status as i32,
        Err(_) => {
            unsafe { sys_set_config(entry as *const SyscallEntry) };
            // SAFETY: sys_invoke_4 expects the Win64 ABI; the trailing word is shadow.
            unsafe { sys_invoke_4(handle as usize, alertable as usize, timeout as usize, 0) }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    /// 确保间接 syscall 表已初始化；独立运行该模块测试时不依赖用例顺序。
    fn ensure_syscall_table() {
        let _ = crate::syscall::init();
        assert!(
            crate::syscall::table().is_some(),
            "syscall table init failed; cannot exercise uwd wrappers"
        );
    }

    #[test]
    fn uwd_spoofed_memory_syscall_roundtrip() {
        ensure_syscall_table();
        let tbl = crate::syscall::table().expect("syscall table");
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

    /// `NtCreateThreadEx` 有 11 个参数（7 个走栈），用于验证 uwd 合成栈
    /// 对多参数 Win64 栈参数的传递；同时覆盖 wait / close 两个 wrapper。
    #[test]
    fn uwd_spoofed_create_thread_ex_runs_and_closes() {
        use std::sync::atomic::{AtomicBool, Ordering};

        ensure_syscall_table();

        static WORKER_RAN: AtomicBool = AtomicBool::new(false);
        extern "system" fn worker(_argument: *mut c_void) -> i32 {
            WORKER_RAN.store(true, Ordering::SeqCst);
            42
        }

        let mut handle: isize = 0;
        let status = crate::syscall::nt_create_thread_ex(
            &mut handle,
            0x001F_FFFF, // THREAD_ALL_ACCESS
            std::ptr::null_mut(),
            -1, // current process pseudo handle
            worker as *const c_void,
            std::ptr::null(),
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
        );
        assert_eq!(status, 0, "uwd NtCreateThreadEx failed");
        assert_ne!(handle, 0, "uwd NtCreateThreadEx returned null handle");

        for _ in 0..100_000 {
            if WORKER_RAN.load(Ordering::SeqCst) {
                break;
            }
            std::thread::yield_now();
        }
        assert!(WORKER_RAN.load(Ordering::SeqCst), "thread start routine did not run");

        let mut timeout: i64 = -10_000_000; // 1 second in 100ns units
        let status = crate::syscall::nt_wait_for_single_object(handle, false, &mut timeout);
        assert_eq!(status, 0, "uwd NtWaitForSingleObject failed");

        let status = crate::syscall::nt_close(handle);
        assert_eq!(status, 0, "uwd NtClose failed");
    }
}
