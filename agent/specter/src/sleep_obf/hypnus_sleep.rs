//! Upstream `hypnus` 0.2.0 sleep obfuscation, limited to the PE header page.
//!
//! This is an experimental, non-default Specter sleep technique. It hands the
//! current module's first page to upstream `hypnus` (timer/thread-pool ROP
//! sleep) and verifies the page bytes and protection afterwards. `.rdata`,
//! `.text`, heap and other threads' data are deliberately not touched here.
//!
//! Upstream `hypnus` returns `()` and silently returns when its setup fails,
//! so this wrapper checks elapsed time, restores/validates the header page and
//! lets the caller fall back to plain sleep on any failure.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use windows_sys::Win32::System::Memory::{
    MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualProtect, VirtualQuery,
};

/// Upstream hypnus sleep strategies.
#[derive(Clone, Copy, Debug)]
pub enum HypnusStrategy {
    /// Thread-pool timer (`TpSetTimer`) chain.
    Timer,
    /// Thread-pool wait (`TpSetWait`) chain.
    Wait,
    /// APC (`NtQueueApcThread`) chain, based on Foliage.
    Foliage,
}

/// Size of the PE header page protected by this experimental technique.
const HEADER_PAGE_SIZE: usize = 0x1000;

/// Tolerance for the upstream library returning just before the nominal wall
/// clock deadline. An early return beyond this is treated as a setup failure.
const EARLY_RETURN_TOLERANCE: Duration = Duration::from_millis(100);

/// Guards against two sleep windows operating on the same module header.
static ACTIVE: AtomicU32 = AtomicU32::new(0);

/// Errors returned by [`hypnus_sleep`].
#[derive(Debug, Error)]
pub enum HypnusSleepError {
    /// The current module base could not be resolved.
    #[error("failed to locate current module image")]
    ModuleBase,
    /// `VirtualQuery` could not describe the header page.
    #[error("failed to query PE header page")]
    QueryHeader,
    /// The first committed region is smaller than one page.
    #[error("PE header region too small: {0} bytes")]
    HeaderTooSmall(usize),
    /// Upstream returned before the requested sleep window completed.
    #[error("upstream sleep returned early: elapsed={elapsed:?}, expected={expected:?}")]
    EarlyReturn { elapsed: Duration, expected: Duration },
    /// Header page bytes differed after the upstream sleep returned.
    #[error("PE header page bytes were not restored")]
    HeaderNotRestored,
    /// Header page protection differed after the upstream sleep returned.
    #[error("PE header page protection was not restored")]
    ProtectionNotRestored,
    /// Header page protection could not be queried after sleep.
    #[error("failed to query PE header page after sleep")]
    QueryAfterSleep,
}

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.store(0, Ordering::Release);
    }
}

fn query_header(base: *mut u8) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { mem::zeroed() };
    let queried =
        unsafe { VirtualQuery(base.cast(), &mut info, mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    (queried != 0).then_some(info)
}

/// Restore the header page from the pre-sleep backup and reinstates its
/// original protection. Best-effort: called only after upstream returned.
fn restore_header(base: *mut u8, backup: &[u8; HEADER_PAGE_SIZE], old_protect: u32) {
    let mut ignored = 0u32;
    let _ = unsafe { VirtualProtect(base.cast(), HEADER_PAGE_SIZE, PAGE_READWRITE, &mut ignored) };
    unsafe {
        ptr::copy_nonoverlapping(backup.as_ptr(), base, HEADER_PAGE_SIZE);
    }
    let _ = unsafe { VirtualProtect(base.cast(), HEADER_PAGE_SIZE, old_protect, &mut ignored) };
}

/// Perform one upstream `hypnus` sleep while protecting the PE header page.
///
/// `duration_ms` is rounded up to whole seconds because upstream `hypnus`
/// takes seconds. Returns an error if upstream appears to have failed early,
/// or if the header bytes/protection were not restored; the caller then falls
/// back to plain sleep.
pub fn hypnus_sleep(duration_ms: u64, strategy: HypnusStrategy) -> Result<(), HypnusSleepError> {
    if duration_ms == 0 {
        return Ok(());
    }
    if ACTIVE.swap(1, Ordering::AcqRel) != 0 {
        // Do not run two upstream sleep chains over the same header page.
        std::thread::sleep(Duration::from_millis(duration_ms));
        return Ok(());
    }
    let _guard = ActiveGuard;
    hypnus_sleep_inner(duration_ms, strategy)
}

fn hypnus_sleep_inner(duration_ms: u64, strategy: HypnusStrategy) -> Result<(), HypnusSleepError> {
    let hmodule = crate::dynapi::get_module_handle_w(ptr::null());
    if hmodule.is_null() {
        return Err(HypnusSleepError::ModuleBase);
    }
    let base = hmodule.cast::<u8>();
    let before = query_header(base).ok_or(HypnusSleepError::QueryHeader)?;
    if before.RegionSize < HEADER_PAGE_SIZE {
        return Err(HypnusSleepError::HeaderTooSmall(before.RegionSize));
    }
    let old_protect = before.Protect;
    let mut backup = [0u8; HEADER_PAGE_SIZE];
    unsafe {
        ptr::copy_nonoverlapping(base, backup.as_mut_ptr(), HEADER_PAGE_SIZE);
    }

    let seconds = duration_ms.div_ceil(1000).max(1);
    let expected = Duration::from_secs(seconds);
    let started = Instant::now();
    match strategy {
        HypnusStrategy::Timer => {
            hypnus::timer!(base.cast::<c_void>(), HEADER_PAGE_SIZE as u64, seconds);
        }
        HypnusStrategy::Wait => {
            hypnus::wait!(base.cast::<c_void>(), HEADER_PAGE_SIZE as u64, seconds);
        }
        HypnusStrategy::Foliage => {
            hypnus::foliage!(base.cast::<c_void>(), HEADER_PAGE_SIZE as u64, seconds);
        }
    }
    let elapsed = started.elapsed();

    let Some(after) = query_header(base) else {
        restore_header(base, &backup, old_protect);
        return Err(HypnusSleepError::QueryAfterSleep);
    };
    let current = unsafe { std::slice::from_raw_parts(base, HEADER_PAGE_SIZE) };
    if current != backup {
        restore_header(base, &backup, old_protect);
        return Err(HypnusSleepError::HeaderNotRestored);
    }
    if after.Protect != old_protect {
        // hypnus 0.2.0 restores its own requested protection (PAGE_EXECUTE_READ)
        // rather than the page's original protection. The wrapper restores the
        // original protection after verifying the bytes.
        let mut ignored = 0u32;
        let restored =
            unsafe { VirtualProtect(base.cast(), HEADER_PAGE_SIZE, old_protect, &mut ignored) };
        if restored == 0 {
            restore_header(base, &backup, old_protect);
            return Err(HypnusSleepError::ProtectionNotRestored);
        }
    }
    if elapsed.saturating_add(EARLY_RETURN_TOLERANCE) < expected {
        return Err(HypnusSleepError::EarlyReturn { elapsed, expected });
    }
    Ok(())
}
