//! Isolated feasibility spike for `uwd` 0.3.5 stack-spoofed syscalls on GNU x64.

#![allow(unsafe_code)]

use core::ffi::c_void;

/// Allocate one RWX-free page via uwd's `syscall!` macro (SpoofKind::Syscall).
pub fn syscall_alloc_page() -> Result<*mut c_void, String> {
    let mut addr: usize = 0;
    let mut size: usize = 0x1000usize;
    let status = uwd::syscall!(
        "NtAllocateVirtualMemory",
        -1isize,
        uwd::AsPointer::as_ptr_mut(&mut addr),
        0usize,
        uwd::AsPointer::as_ptr_mut(&mut size),
        0x3000usize,
        0x04usize
    )
    .map_err(|error| format!("{error:?}"))? as i32;
    if status != 0 || addr == 0 {
        return Err(format!("NtAllocateVirtualMemory failed: {status:#X}"));
    }
    Ok(addr as *mut c_void)
}

/// Free a page allocated by [`syscall_alloc_page`] via uwd's `syscall!` macro.
pub fn syscall_free_page(addr: *mut c_void) -> Result<(), String> {
    let mut addr = addr as usize;
    let mut size: usize = 0usize;
    let status = uwd::syscall!(
        "NtFreeVirtualMemory",
        -1isize,
        uwd::AsPointer::as_ptr_mut(&mut addr),
        uwd::AsPointer::as_ptr_mut(&mut size),
        0x8000usize
    )
    .map_err(|error| format!("{error:?}"))? as i32;
    if status != 0 {
        return Err(format!("NtFreeVirtualMemory failed: {status:#X}"));
    }
    Ok(())
}

/// Call a Win32 function via uwd's `spoof!` macro.
pub fn spoof_win32_sleep() -> bool {
    let kernel32 = dinvk::module::get_module_address("kernel32.dll", None);
    let sleep = dinvk::module::get_proc_address(kernel32, "Sleep", None);
    if sleep.is_null() {
        return false;
    }
    let _ = uwd::spoof!(sleep, 0u32);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uwd_syscall_alloc_free_roundtrip() {
        let addr = syscall_alloc_page().expect("uwd syscall allocate");
        syscall_free_page(addr).expect("uwd syscall free");
    }

    #[test]
    fn uwd_spoof_win32_call() {
        assert!(spoof_win32_sleep(), "uwd spoof Win32 call failed");
    }

    #[test]
    fn uwd_syscall_repeat_stress() {
        for _ in 0..50 {
            let addr = syscall_alloc_page().expect("repeat allocate");
            syscall_free_page(addr).expect("repeat free");
        }
    }
}
