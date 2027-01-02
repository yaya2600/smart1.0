//! Sleep obfuscation for the Specter agent.
//!
//! Implements Cronos-style timer-callback sleep obfuscation: XOR-encrypts the
//! PE headers and the `.rdata` section during the sleep window using Windows
//! timer-queue callbacks. No agent threads are suspended — the calling thread
//! parks itself in `WaitForSingleObject` (a kernel wait) while two timer-pool
//! callbacks perform the encrypt → sleep → decrypt sequence.
//!
//! # Technique identifiers
//!
//! | Value | Constant                      | Description                                      |
//! |-------|-------------------------------|--------------------------------------------------|
//! | 0     | [`SLEEP_TECHNIQUE_NONE`]      | Plain sleep, no obfuscation                      |
//! | 1     | [`SLEEP_TECHNIQUE_CRONOS`]    | Timer-callback PE stomp + XOR                    |
//! | 2     | [`SLEEP_TECHNIQUE_HEAP_ENC`]  | Cronos + heap block XOR encryption at rest       |
//! | 3     | [`SLEEP_TECHNIQUE_HARDENED`]  | Cronos + header NOACCESS (default)               |
//! | 4     | [`SLEEP_TECHNIQUE_EVENT`]     | Event-based PE-header obfuscation                |
//! | 5     | [`SLEEP_TECHNIQUE_HYPNUS`]    | Upstream hypnus timer sleep, header page only    |
//! | 6     | [`SLEEP_TECHNIQUE_HYPNUS_WAIT`] | Upstream hypnus wait sleep, header page only   |
//! | 7     | [`SLEEP_TECHNIQUE_HYPNUS_FOLIAGE`] | Upstream hypnus APC sleep, header page only |
//!
//! # Windows implementation notes
//!
//! On Windows, [`SLEEP_TECHNIQUE_CRONOS`] does the following:
//!
//! 1. Locates the agent module image via `GetModuleHandleW(NULL)`.
//! 2. Backs up the first page of PE headers (DOS + NT + section table).
//! 3. Finds the `.rdata` section (read-only data: strings, vtables, config).
//!    `.rdata` and heap encryption are only performed when the process is
//!    genuinely single-threaded; see *Limitations* below.
//! 4. Generates a fresh 32-byte random XOR key.
//! 5. Creates a timer queue and schedules two one-shot callbacks:
//!    - **Encrypt callback** (T = 0 ms): change header page to RW, zero headers;
//!      change `.rdata` to RW, XOR-encrypt with the random key.
//!    - **Decrypt callback** (T = `duration_ms`): XOR-decrypt `.rdata`, restore
//!      protection; restore PE headers from backup, restore protection; signal
//!      the completion event.
//! 6. Parks the calling thread on `WaitForSingleObject(done_event)`.
//! 7. Cleans up the timer queue and event handle.
//!
//! # Limitations
//!
//! The `.text` section (agent code) is **not** encrypted during sleep. Doing
//! so would require a position-independent decrypt stub residing outside the
//! module image — this is the approach used by Demon's Ekko/Zilean ROP chains
//! and is tracked for Specter in a follow-up issue.
//!
//! `.rdata` and heap contents are live memory shared with every other thread in
//! the process. XOR-encrypting them while another thread is running makes that
//! thread read scrambled strings, constants, or allocator metadata and crashes
//! the agent. `cronos_sleep` therefore counts the process threads first: only a
//! genuinely single-threaded process gets full `.rdata`/heap encryption; a
//! multi-threaded process degrades to PE-header stomping only. This is a
//! deliberate safety trade-off, not an oversight.
//!
//! On non-Windows targets (Linux CI cross-compile), both techniques fall back
//! to a plain Tokio sleep.

use std::time::Duration;

#[cfg(windows)]
#[allow(unsafe_code)]
mod cronos;

#[cfg(windows)]
#[allow(unsafe_code)]
mod event_sleep;

#[cfg(windows)]
#[allow(unsafe_code)]
mod hypnus_sleep;

/// Technique identifier: plain sleep, no obfuscation.
pub const SLEEP_TECHNIQUE_NONE: u32 = 0;

/// Technique identifier: Cronos-style timer-callback obfuscation.
///
/// On Windows: backs up and zeros the PE headers and XOR-encrypts the
/// `.rdata` section while the agent is sleeping. On non-Windows builds,
/// falls back to a plain Tokio sleep.
pub const SLEEP_TECHNIQUE_CRONOS: u32 = 1;

/// Technique identifier: Cronos obfuscation **plus** heap encryption at rest.
///
/// On Windows: performs all steps of [`SLEEP_TECHNIQUE_CRONOS`] and
/// additionally XOR-encrypts the contents of every allocated block in the
/// default process heap for the duration of the sleep window.  The heap key
/// is generated fresh each sleep cycle and is independent of the `.rdata`
/// key.  Heap encryption is only performed when the process is genuinely
/// single-threaded; otherwise it is skipped along with `.rdata` encryption.
///
/// # Safety note
///
/// Heap encryption corrupts in-flight allocations for any thread that
/// accesses heap memory during the sleep window.  This technique is only
/// safe when the agent is the sole active thread (or when all other threads
/// have been suspended before the sleep begins).  In a multi-threaded
/// runtime (e.g. a full Tokio executor) use this technique only if you
/// understand the consequences.
///
/// On non-Windows builds falls back to a plain Tokio sleep.
pub const SLEEP_TECHNIQUE_HEAP_ENC: u32 = 2;

/// Technique identifier: hardened Cronos. Heap encryption when the process is
/// single-threaded, and the PE header page is switched to `PAGE_NOACCESS`
/// after zeroing for the duration of the sleep window.
pub const SLEEP_TECHNIQUE_HARDENED: u32 = 3;

/// Technique identifier: event-based PE-header obfuscation (no timer queue).
///
/// Uses a single kernel event wait instead of Windows timer-queue callbacks,
/// with a short RW -> NOACCESS -> restore window on the PE header page. Does
/// not touch `.rdata` or heap allocations, so it is safe in multi-threaded
/// runtimes and avoids the timer-queue telemetry associated with Cronos.
pub const SLEEP_TECHNIQUE_EVENT: u32 = 4;

/// Technique identifier: upstream `hypnus` 0.2.0 timer sleep over the PE
/// header page.
///
/// Experimental and non-default. This only protects the module's first page;
/// it does not encrypt `.rdata`, `.text`, heap or other process data. Upstream
/// sleeps in whole seconds, so sub-second requests are rounded up. Any setup
/// or restore failure falls back to a plain sleep.
pub const SLEEP_TECHNIQUE_HYPNUS: u32 = 5;

/// Technique identifier: upstream `hypnus` wait (`TpSetWait`) sleep over the
/// PE header page. Experimental, non-default, Windows only.
pub const SLEEP_TECHNIQUE_HYPNUS_WAIT: u32 = 6;

/// Technique identifier: upstream `hypnus` APC (`NtQueueApcThread`) sleep over
/// the PE header page. Experimental, non-default, Windows only.
pub const SLEEP_TECHNIQUE_HYPNUS_FOLIAGE: u32 = 7;

/// Maximum single obfuscated sleep window in milliseconds (WS-F7 OPSEC).
///
/// Long sleeps (e.g. working-hours waits) are split into bounded windows so
/// PE-header/heap encryption is periodically restored and the agent remains
/// responsive to shutdown/kill-date checks between windows.
const MAX_SLEEP_WINDOW_MS: u64 = 60_000;

/// Perform an optionally obfuscated sleep.
///
/// When `technique` is [`SLEEP_TECHNIQUE_CRONOS`] on Windows, timer-queue
/// callbacks encrypt the agent's read-only data section and stomp the PE
/// headers while the agent is sleeping. All obfuscation is transparent to
/// the caller; the function returns only after decryption is complete.
///
/// Falls back to a plain Tokio sleep on non-Windows targets, on
/// [`SLEEP_TECHNIQUE_NONE`], or when the Windows obfuscation path fails
/// (with a warning log).
///
/// A zero-duration sleep is a no-op regardless of technique.
pub async fn obfuscated_sleep(duration_ms: u64, technique: u32) {
    if duration_ms == 0 {
        return;
    }
    // F7: cap each obfuscated window; long waits become a sequence of short
    // windows rather than one multi-hour encrypted/NOACCESS state.
    let mut remaining = duration_ms;
    while remaining > 0 {
        let slice = remaining.min(MAX_SLEEP_WINDOW_MS);
        sleep_window(slice, technique).await;
        remaining = remaining.saturating_sub(slice);
    }
}

async fn sleep_window(duration_ms: u64, technique: u32) {
    #[cfg(windows)]
    if technique == SLEEP_TECHNIQUE_HYPNUS
        || technique == SLEEP_TECHNIQUE_HYPNUS_WAIT
        || technique == SLEEP_TECHNIQUE_HYPNUS_FOLIAGE
    {
        use tracing::warn;
        let strategy = match technique {
            SLEEP_TECHNIQUE_HYPNUS => hypnus_sleep::HypnusStrategy::Timer,
            SLEEP_TECHNIQUE_HYPNUS_WAIT => hypnus_sleep::HypnusStrategy::Wait,
            _ => hypnus_sleep::HypnusStrategy::Foliage,
        };
        match tokio::task::spawn_blocking(move || hypnus_sleep::hypnus_sleep(duration_ms, strategy))
            .await
        {
            Ok(Ok(())) => return,
            Ok(Err(e)) => {
                warn!("hypnus sleep obfuscation failed ({e}); falling back to plain sleep")
            }
            Err(_) => warn!("hypnus sleep task panicked; falling back to plain sleep"),
        }
    }

    #[cfg(windows)]
    if technique == SLEEP_TECHNIQUE_EVENT {
        use tracing::warn;
        match tokio::task::spawn_blocking(move || event_sleep::event_sleep(duration_ms)).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => {
                warn!("event sleep obfuscation failed ({e}); falling back to plain sleep")
            }
            Err(_) => warn!("event sleep task panicked; falling back to plain sleep"),
        }
    }

    #[cfg(windows)]
    if technique == SLEEP_TECHNIQUE_CRONOS
        || technique == SLEEP_TECHNIQUE_HEAP_ENC
        || technique == SLEEP_TECHNIQUE_HARDENED
    {
        use tracing::warn;
        let heap_enc =
            technique == SLEEP_TECHNIQUE_HEAP_ENC || technique == SLEEP_TECHNIQUE_HARDENED;
        let harden_headers = technique == SLEEP_TECHNIQUE_HARDENED;

        // Guard: heap encryption XOR-scrambles every live heap allocation for
        // the duration of the sleep window.  That is only safe when no other
        // thread accesses heap memory during the window.  In a Tokio
        // multi-threaded runtime the async worker threads keep running while
        // spawn_blocking executes, so concurrent heap accesses corrupt
        // arbitrary in-flight data.  Detect this and downgrade to
        // SLEEP_TECHNIQUE_CRONOS (PE-header + .rdata obfuscation only, which
        // does not touch heap allocations) rather than silently corrupting
        // memory.
        let heap_enc = if heap_enc {
            let num_workers = tokio::runtime::Handle::current().metrics().num_workers();
            if num_workers > 1 {
                warn!(
                    num_workers,
                    "SLEEP_TECHNIQUE_HEAP_ENC requested in a {num_workers}-worker Tokio \
                     runtime; downgrading to SLEEP_TECHNIQUE_CRONOS to prevent heap corruption"
                );
                false
            } else {
                heap_enc
            }
        } else {
            heap_enc
        };

        match tokio::task::spawn_blocking(move || {
            cronos::cronos_sleep(duration_ms, heap_enc, harden_headers)
        })
        .await
        {
            Ok(Ok(())) => return,
            Ok(Err(e)) => {
                warn!("sleep obfuscation failed ({e}); falling back to plain sleep");
            }
            Err(_) => {
                warn!("sleep obfuscation task panicked; falling back to plain sleep");
            }
        }
    }

    // On non-Windows builds the technique parameter has no effect; all
    // techniques fall back to a plain Tokio sleep.
    #[cfg(not(windows))]
    let _ = technique;

    tokio::time::sleep(Duration::from_millis(duration_ms)).await;
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Zero-duration sleeps should return immediately for any technique.
    #[tokio::test]
    async fn zero_duration_is_noop() {
        let start = std::time::Instant::now();
        obfuscated_sleep(0, SLEEP_TECHNIQUE_NONE).await;
        obfuscated_sleep(0, SLEEP_TECHNIQUE_CRONOS).await;
        obfuscated_sleep(0, 99).await;
        // All three calls should complete well under 100 ms combined.
        assert!(
            start.elapsed().as_millis() < 100,
            "zero-duration sleep took too long: {} ms",
            start.elapsed().as_millis()
        );
    }

    /// `SLEEP_TECHNIQUE_NONE` must sleep for at least the requested duration.
    #[tokio::test]
    async fn plain_sleep_respects_duration() {
        let start = std::time::Instant::now();
        obfuscated_sleep(50, SLEEP_TECHNIQUE_NONE).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 50, "plain sleep completed too early: {ms} ms");
    }

    /// Unknown technique identifiers must fall back to a plain sleep.
    #[tokio::test]
    async fn unknown_technique_falls_back_to_plain_sleep() {
        let start = std::time::Instant::now();
        obfuscated_sleep(50, 42).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 50, "unknown-technique sleep completed too early: {ms} ms");
    }

    /// All three technique constants must be distinct.
    #[test]
    fn technique_constants_are_distinct() {
        assert_ne!(SLEEP_TECHNIQUE_NONE, SLEEP_TECHNIQUE_CRONOS);
        assert_ne!(SLEEP_TECHNIQUE_NONE, SLEEP_TECHNIQUE_HEAP_ENC);
        assert_ne!(SLEEP_TECHNIQUE_CRONOS, SLEEP_TECHNIQUE_HEAP_ENC);
        assert_ne!(SLEEP_TECHNIQUE_HARDENED, SLEEP_TECHNIQUE_HEAP_ENC);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS, SLEEP_TECHNIQUE_HARDENED);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS, SLEEP_TECHNIQUE_EVENT);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS, SLEEP_TECHNIQUE_NONE);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS_WAIT, SLEEP_TECHNIQUE_HYPNUS);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS_FOLIAGE, SLEEP_TECHNIQUE_HYPNUS);
        assert_ne!(SLEEP_TECHNIQUE_HYPNUS_FOLIAGE, SLEEP_TECHNIQUE_HYPNUS_WAIT);
    }

    /// On non-Windows, [`SLEEP_TECHNIQUE_HEAP_ENC`] must fall back to plain
    /// sleep and still respect the requested duration.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn heap_enc_falls_back_on_non_windows() {
        let start = std::time::Instant::now();
        obfuscated_sleep(50, SLEEP_TECHNIQUE_HEAP_ENC).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 50, "HeapEnc fallback sleep completed too early: {ms} ms");
    }

    /// On Windows, [`SLEEP_TECHNIQUE_HEAP_ENC`] must sleep for the full
    /// requested duration and restore the module image correctly.
    #[cfg(windows)]
    #[tokio::test]
    async fn heap_enc_sleep_respects_duration_on_windows() {
        let start = std::time::Instant::now();
        obfuscated_sleep(100, SLEEP_TECHNIQUE_HEAP_ENC).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 100, "HeapEnc sleep completed too early: {ms} ms");
    }

    /// Verify that the PE image is intact after a heap-enc sleep on Windows.
    #[cfg(windows)]
    #[tokio::test]
    async fn heap_enc_sleep_restores_pe_headers() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        #[allow(unsafe_code)]
        let magic_before = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        obfuscated_sleep(50, SLEEP_TECHNIQUE_HEAP_ENC).await;

        #[allow(unsafe_code)]
        let magic_after = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        assert_eq!(magic_before, magic_after, "PE MZ magic was not restored after HeapEnc sleep");
        assert_eq!(magic_after, [b'M', b'Z'], "MZ magic does not match expected value");
    }

    /// hardened 模式：睡眠期 PE 头页被锁成 NOACCESS，结束后必须恢复原样。
    #[cfg(windows)]
    #[tokio::test]
    async fn hardened_sleep_restores_pe_header_magic() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        #[allow(unsafe_code)]
        let magic_before = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        obfuscated_sleep(50, SLEEP_TECHNIQUE_HARDENED).await;

        #[allow(unsafe_code)]
        let magic_after = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        assert_eq!(magic_before, magic_after, "hardened sleep must restore the PE header");
    }

    /// 新 sleep 技术必须直接通过上游 hypnus 跑通，而不是悄悄回退到普通睡眠。
    #[cfg(windows)]
    #[allow(unsafe_code)]
    #[test]
    fn hypnus_sleep_direct_roundtrip_succeeds() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};

        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as *mut u8;
        assert!(!base.is_null(), "module base must exist");
        let mut before: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        assert_ne!(
            unsafe {
                VirtualQuery(
                    base.cast(),
                    &mut before,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            },
            0,
            "before VirtualQuery must succeed"
        );
        let before_bytes = unsafe { std::slice::from_raw_parts(base, 0x1000) }.to_vec();
        let strategies = [
            hypnus_sleep::HypnusStrategy::Timer,
            hypnus_sleep::HypnusStrategy::Wait,
            hypnus_sleep::HypnusStrategy::Foliage,
        ];
        let mut after: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        for strategy in strategies {
            let started = std::time::Instant::now();
            hypnus_sleep::hypnus_sleep(1000, strategy)
                .expect("upstream hypnus sleep should succeed");
            let elapsed = started.elapsed();
            assert!(
                elapsed >= std::time::Duration::from_millis(900),
                "{strategy:?} returned too early: {elapsed:?}"
            );
            let after_bytes = unsafe { std::slice::from_raw_parts(base, 0x1000) };
            assert_eq!(
                before_bytes.as_slice(),
                after_bytes,
                "{strategy:?}: PE header page bytes changed"
            );
            assert_ne!(
                unsafe {
                    VirtualQuery(
                        base.cast(),
                        &mut after,
                        std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                },
                0,
                "{strategy:?}: after VirtualQuery must succeed"
            );
            assert_eq!(before.Protect, after.Protect, "{strategy:?}: PE header protection changed");
        }
    }

    /// 新睡眠模式在真实 Tokio 多线程 runtime + spawn_blocking 路径上必须正常返回。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hypnus_sleep_is_safe_in_multi_thread_runtime() {
        for technique in
            [SLEEP_TECHNIQUE_HYPNUS, SLEEP_TECHNIQUE_HYPNUS_WAIT, SLEEP_TECHNIQUE_HYPNUS_FOLIAGE]
        {
            let start = std::time::Instant::now();
            obfuscated_sleep(1000, technique).await;
            assert!(
                start.elapsed() >= std::time::Duration::from_millis(900),
                "hypnus technique {technique} in multi-thread runtime completed too early"
            );
        }
    }

    /// 页对齐区域保护：拒绝非法区域，成功保护并恢复 2 页自定义缓冲。
    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn hypnus_sleep_region_validates_and_restores_buffer() {
        use std::alloc::{Layout, alloc_zeroed, dealloc};
        use windows_sys::Win32::System::Memory::VirtualQuery;

        const PAGE: usize = 0x1000;
        let layout = Layout::from_size_align(PAGE * 2, PAGE).expect("aligned layout");
        let ptr = unsafe { alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "aligned allocation failed");
        let data = unsafe { std::slice::from_raw_parts_mut(ptr, PAGE * 2) };
        for (index, byte) in data.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(13).wrapping_add(7);
        }
        let before = data.to_vec();

        assert!(matches!(
            hypnus_sleep::hypnus_sleep_region(
                std::ptr::null_mut(),
                PAGE,
                1000,
                hypnus_sleep::HypnusStrategy::Timer
            ),
            Err(hypnus_sleep::HypnusSleepError::InvalidRegion)
        ));
        assert!(matches!(
            hypnus_sleep::hypnus_sleep_region(
                unsafe { ptr.add(1) },
                PAGE,
                1000,
                hypnus_sleep::HypnusStrategy::Timer
            ),
            Err(hypnus_sleep::HypnusSleepError::InvalidRegion)
        ));
        assert!(matches!(
            hypnus_sleep::hypnus_sleep_region(
                ptr,
                PAGE + 1,
                1000,
                hypnus_sleep::HypnusStrategy::Timer
            ),
            Err(hypnus_sleep::HypnusSleepError::InvalidRegion)
        ));

        hypnus_sleep::hypnus_sleep_region(ptr, PAGE * 2, 1000, hypnus_sleep::HypnusStrategy::Timer)
            .expect("aligned 2-page region should be protected and restored");
        assert_eq!(data, before.as_slice(), "protected buffer bytes changed");
        let mut info: windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION =
            unsafe { std::mem::zeroed() };
        assert_ne!(unsafe { VirtualQuery(ptr.cast(), &mut info, std::mem::size_of_val(&info)) }, 0);
        assert_eq!(info.Protect, windows_sys::Win32::System::Memory::PAGE_READWRITE);
        unsafe { dealloc(ptr, layout) };
    }

    /// On non-Windows, [`SLEEP_TECHNIQUE_CRONOS`] must fall back to plain
    /// sleep and still respect the requested duration.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn cronos_falls_back_on_non_windows() {
        let start = std::time::Instant::now();
        obfuscated_sleep(50, SLEEP_TECHNIQUE_CRONOS).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 50, "Cronos fallback sleep completed too early: {ms} ms");
    }

    /// On Windows, [`SLEEP_TECHNIQUE_CRONOS`] must sleep for the full
    /// requested duration and restore the module image correctly.
    #[cfg(windows)]
    #[tokio::test]
    async fn cronos_sleep_respects_duration_on_windows() {
        let start = std::time::Instant::now();
        obfuscated_sleep(100, SLEEP_TECHNIQUE_CRONOS).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 100, "Cronos sleep completed too early: {ms} ms");
    }

    /// Verify that the PE image is intact after a Cronos sleep on Windows.
    #[cfg(windows)]
    #[tokio::test]
    async fn cronos_sleep_restores_pe_headers() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        // Snapshot the first two bytes (MZ magic) before the obfuscated sleep.
        #[allow(unsafe_code)]
        let magic_before = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        obfuscated_sleep(50, SLEEP_TECHNIQUE_CRONOS).await;

        // After the sleep, the MZ magic must be restored.
        #[allow(unsafe_code)]
        let magic_after = unsafe {
            let base = GetModuleHandleW(std::ptr::null()) as *const u8;
            [*base, *base.add(1)]
        };

        assert_eq!(magic_before, magic_after, "PE MZ magic was not restored after Cronos sleep");
        assert_eq!(magic_after, [b'M', b'Z'], "MZ magic does not match expected value");
    }

    /// [`SLEEP_TECHNIQUE_HEAP_ENC`] must complete without panic or corruption
    /// when called from inside a multi-threaded Tokio runtime.
    ///
    /// On Windows the multi-worker guard downgrades the technique to CRONOS;
    /// on all other platforms the plain-sleep fallback is used.  Either way
    /// the function must sleep for at least the requested duration.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn heap_enc_is_safe_in_multi_thread_runtime() {
        let start = std::time::Instant::now();
        obfuscated_sleep(50, SLEEP_TECHNIQUE_HEAP_ENC).await;
        let ms = start.elapsed().as_millis();
        assert!(ms >= 50, "HeapEnc sleep in multi-thread runtime completed too early: {ms} ms");
    }

    /// 非 Windows 上 hypnus 模式必须退回普通睡眠并满足请求时间。
    #[cfg(not(windows))]
    #[tokio::test]
    async fn hypnus_falls_back_on_non_windows() {
        for technique in
            [SLEEP_TECHNIQUE_HYPNUS, SLEEP_TECHNIQUE_HYPNUS_WAIT, SLEEP_TECHNIQUE_HYPNUS_FOLIAGE]
        {
            let start = std::time::Instant::now();
            obfuscated_sleep(50, technique).await;
            assert!(
                start.elapsed().as_millis() >= 50,
                "hypnus technique {technique} fallback sleep completed too early"
            );
        }
    }

    /// When the Tokio runtime has more than one worker, the number of workers
    /// reported by `Handle::current().metrics().num_workers()` must be > 1 so
    /// the guard condition triggers correctly.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tokio_metrics_report_multiple_workers_in_mt_runtime() {
        let num_workers = tokio::runtime::Handle::current().metrics().num_workers();
        assert!(
            num_workers > 1,
            "expected > 1 Tokio workers in multi_thread runtime, got {num_workers}"
        );
    }
}
