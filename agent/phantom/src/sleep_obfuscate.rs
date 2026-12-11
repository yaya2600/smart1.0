//! Sleep obfuscation via `mprotect` — marks heap pages `PROT_NONE` during sleep.
//!
//! During the sleep window between agent check-ins an agent's heap contains
//! plaintext config data (callback URLs, session keys, etc.) that an EDR memory
//! scanner can trivially read.  This module provides an obfuscated sleep that
//! marks anonymous heap-backed pages `PROT_NONE` for the duration of the sleep,
//! making their contents unreadable to external scanners and kernel-assisted
//! inspection tools such as `ptrace` / `/proc/<pid>/mem`.
//!
//! # Safety requirements
//!
//! `mprotect(PROT_NONE)` on heap pages must only happen while no other thread is
//! accessing heap-allocated data.
//!
//! **This module requires two invariants to hold together:**
//!
//! 1. **`current_thread` Tokio runtime** — Phantom's `main.rs` uses
//!    `#[tokio::main(flavor = "current_thread")]`.  A multi-thread runtime
//!    keeps async worker threads alive during sleep; those threads access
//!    heap-allocated Tokio internals (task queues, timer wheel, signal driver)
//!    and will SIGSEGV during the PROT_NONE window regardless of `epoll` state.
//!
//! 2. **`blocking_sleep` called directly, not via `spawn_blocking`** — The
//!    run loop calls `blocking_sleep(delay, mode)` as a plain blocking call on
//!    the executor thread.  Using `spawn_blocking` would allow the Tokio
//!    scheduler to run other tasks (timers, spawned cleanup tasks, I/O events)
//!    on the main thread while a separate blocking thread holds PROT_NONE,
//!    creating the same race.  With a direct blocking call on the single
//!    executor thread, the thread blocks in `nanosleep` — no concurrent
//!    userspace code runs and no heap access is possible.
//!
//! All storage used between the `mprotect(PROT_NONE)` and `mprotect` restore
//! calls is stack-allocated — no heap access occurs in that window.
//!
//! `current_thread` alone is not sufficient: Tokio's blocking pool (created by
//! `spawn_blocking`, `tokio::net::lookup_host`, or a default reqwest DNS
//! resolver) keeps an OS thread alive for a while. Before protecting the heap
//! we therefore read `Threads:` from `/proc/self/status`; if the process has
//! more than one thread the cycle degrades to a plain `nanosleep`, which is
//! slow-but-safe. Phantom's transport also uses a synchronous DNS resolver so
//! the normal single-threaded path keeps mprotect enabled.

use std::time::Duration;

use tracing::debug;

/// Maximum number of memory regions tracked for a single obfuscation cycle.
const MAX_REGIONS: usize = 128;

/// Stack-allocated buffer size for reading `/proc/self/maps`.
/// 64 KiB is sufficient for a simple agent process; larger maps are truncated
/// (extra regions are silently skipped).
const MAPS_BUF_SIZE: usize = 65_536;

/// `/proc/self/status` 的栈缓冲大小。
/// 该文件只有几 KiB，4 KiB 足够覆盖 `Threads:` 行；读不全时按“线程数未知”处理，
/// 走安全的 plain sleep。
const STATUS_BUF_SIZE: usize = 4_096;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Sleep obfuscation technique used between agent check-ins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SleepMode {
    /// Plain sleep with no memory obfuscation.
    ///
    /// Equivalent to the original `tokio::time::sleep` behaviour.  Use this
    /// when mprotect is unavailable (e.g., under `seccomp` policies that deny
    /// `mprotect`) or for debugging.
    Plain,

    /// Mark anonymous heap pages `PROT_NONE` during sleep and restore on wakeup.
    ///
    /// This is the default technique and requires no additional privileges.
    #[default]
    Mprotect,
}

impl SleepMode {
    /// Parse a [`SleepMode`] from its canonical string representation.
    ///
    /// Returns `None` if `s` is not a recognised mode name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "plain" => Some(Self::Plain),
            "mprotect" => Some(Self::Mprotect),
            _ => None,
        }
    }

    /// Return the canonical lowercase string for this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Mprotect => "mprotect",
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Sleep for `duration` using the selected obfuscation technique.
///
/// This function **blocks the calling thread**.  For [`SleepMode::Mprotect`],
/// the Phantom run loop invokes it **directly** on the `current_thread` runtime
/// (never [`tokio::task::spawn_blocking`]) — see the module-level safety
/// invariants.  [`SleepMode::Plain`] has no such restriction.
///
/// For [`SleepMode::Plain`] this delegates to `libc::nanosleep`.
/// For [`SleepMode::Mprotect`] anonymous heap pages are protected before
/// sleeping and restored afterwards.
pub fn blocking_sleep(duration: Duration, mode: SleepMode) {
    // 用 libc::c_long 而不是 libc::time_t：
    // libc 0.2.80 起 time_t 被标记 deprecated（musl 1.2.0 将改为 64 位，
    // 见 libc issue #1848）。phantom 只面向 x86_64-unknown-linux-musl，
    // 该平台上 c_long 与 time_t 同为 64 位有符号整数，取值完全等价；
    // libc::timespec.tv_sec 的声明类型也是 time_t，赋 c_long 类型匹配。
    let secs = duration.as_secs() as libc::c_long;
    let nsecs = duration.subsec_nanos() as libc::c_long;
    match mode {
        SleepMode::Plain => nanosleep(secs, nsecs),
        SleepMode::Mprotect => mprotect_sleep(secs, nsecs),
    }
}

// ---------------------------------------------------------------------------
// Implementation — mprotect technique
// ---------------------------------------------------------------------------

/// Run one obfuscated sleep cycle.
///
/// The caller supplies pre-converted `secs` / `nsecs` to avoid any heap
/// allocation inside the protected window.
fn mprotect_sleep(secs: libc::c_long, nsecs: libc::c_long) {
    // 多线程进程绝对不能把 [heap] 设为 PROT_NONE：其他线程随时可能访问堆。
    // current_thread runtime 本身只有一个执行线程，但 Tokio 阻塞池、默认 DNS
    // 解析器、spawn_blocking 命令都可能留下额外线程；这里统一兜底。
    let thread_count = process_thread_count();
    if thread_count != Some(1) {
        debug!(
            threads = ?thread_count,
            "mprotect sleep skipped because process is not single-threaded"
        );
        nanosleep(secs, nsecs);
        return;
    }

    // Collect target regions using only stack storage BEFORE calling mprotect.
    let mut regions = [(0usize, 0usize); MAX_REGIONS];
    let count = collect_heap_regions(&mut regions);
    if count == 0 {
        // 没有 [heap] 映射时不值得阻塞信号，直接普通睡眠。
        nanosleep(secs, nsecs);
        return;
    }

    // Block all deliverable signals for this thread while heap pages are
    // inaccessible.  Signal handlers (including those injected by test
    // harnesses and process monitors) may touch heap-allocated data; a
    // delivery during the PROT_NONE window would SIGSEGV.
    let mut old_sigset: libc::sigset_t = unsafe { std::mem::zeroed() };
    let mut full_sigset: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigfillset(&mut full_sigset);
        libc::pthread_sigmask(libc::SIG_BLOCK, &full_sigset, &mut old_sigset);
    }

    // -----------------------------------------------------------------------
    // NO heap allocation or deallocation between here and the restore below.
    // All data lives in `regions` (stack) and `secs`/`nsecs` (registers/stack).
    // Signals are masked — no handler can fault on protected pages.
    // -----------------------------------------------------------------------

    // Mark pages inaccessible.
    protect_regions(&regions[..count], libc::PROT_NONE);

    // Sleep via raw syscall — touches only the stack and register file.
    nanosleep(secs, nsecs);

    // Restore all regions (safe even for those whose protect call failed).
    protect_regions(&regions[..count], libc::PROT_READ | libc::PROT_WRITE);

    // -----------------------------------------------------------------------
    // Heap is accessible again — restore signal mask, logging is safe.
    // -----------------------------------------------------------------------
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, &old_sigset, std::ptr::null_mut());
    }

    debug!(regions = count, "mprotect sleep cycle complete");
}

/// Apply `mprotect(prot)` to each `(start, end)` region.
///
/// Failures are silently ignored: a region that could not be protected is
/// simply left accessible, and an extra `mprotect(PROT_READ|PROT_WRITE)` on an
/// already-accessible page during restore is a no-op.
fn protect_regions(regions: &[(usize, usize)], prot: libc::c_int) {
    for &(start, end) in regions {
        let len = end.wrapping_sub(start);
        if len == 0 {
            continue;
        }
        // SAFETY: Addresses come from `/proc/self/maps` — they are valid mapped
        // pages owned by this process.  Lengths are page-aligned by the kernel.
        unsafe {
            libc::mprotect(start as *mut libc::c_void, len, prot);
        }
    }
}

// ---------------------------------------------------------------------------
// /proc/self/maps parsing — stack-only, no heap
// ---------------------------------------------------------------------------

/// Read `/proc/self/maps` entries into `out` and return the entry count.
///
/// Uses a 64 KiB stack buffer; maps larger than that are truncated and the
/// extra regions are silently ignored.
fn collect_heap_regions(out: &mut [(usize, usize); MAX_REGIONS]) -> usize {
    let mut buf = [0u8; MAPS_BUF_SIZE];
    let n = read_proc_maps(&mut buf);
    if n == 0 {
        return 0;
    }
    parse_maps(&buf[..n], out)
}

/// Read `/proc/self/maps` into `buf` via raw syscalls.
///
/// Returns the number of bytes read, or `0` on error.
fn read_proc_maps(buf: &mut [u8]) -> usize {
    read_proc_file(b"/proc/self/maps\0", buf)
}

/// 用原始系统调用把整个 proc 文件读到 `buf`，返回实际字节数。
///
/// 循环读取以处理短读；缓冲区满后停止。调用期间只使用栈内存。
fn read_proc_file(path: &[u8], buf: &mut [u8]) -> usize {
    // SAFETY: path 来自静态 NUL 结尾字节串；O_RDONLY 不修改调用方状态。
    let fd = unsafe { libc::open(path.as_ptr() as *const libc::c_char, libc::O_RDONLY) };
    if fd < 0 {
        return 0;
    }
    let mut total = 0usize;
    while total < buf.len() {
        // SAFETY: buf[total..] 是有效可写内存，长度如实传入。
        let n = unsafe {
            libc::read(fd, buf[total..].as_mut_ptr() as *mut libc::c_void, buf.len() - total)
        };
        if n <= 0 {
            break;
        }
        total += n as usize;
    }
    // SAFETY: fd 是本次成功打开的文件描述符。
    unsafe { libc::close(fd) };
    total
}

/// 读取当前进程的线程数。
///
/// 返回 `None` 表示 `/proc/self/status` 不可读或格式异常；调用方必须按
/// “不确定即不安全”处理，退化成 plain sleep。
fn process_thread_count() -> Option<usize> {
    let mut buf = [0u8; STATUS_BUF_SIZE];
    let n = read_proc_file(b"/proc/self/status\0", &mut buf);
    if n == 0 {
        return None;
    }
    parse_threads_field(&buf[..n])
}

/// 从 `/proc/self/status` 内容中解析 `Threads:` 字段。
fn parse_threads_field(data: &[u8]) -> Option<usize> {
    for line in data.split(|&b| b == b'\n') {
        let Some(rest) = line.strip_prefix(b"Threads:") else {
            continue;
        };
        let digits = rest.trim_ascii();
        if digits.is_empty() {
            return None;
        }
        let mut value = 0usize;
        for &byte in digits {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value.checked_mul(10)?.checked_add(usize::from(byte - b'0'))?;
        }
        return Some(value);
    }
    None
}

/// Parse a `/proc/self/maps` byte slice into `(start, end)` pairs.
///
/// Only private, readable, writable, non-executable anonymous regions (those
/// tagged `[heap]` or with no pathname) are included.  Stack regions, shared
/// mappings, and file-backed mappings are excluded.
///
/// Returns the number of entries written to `out`.
fn parse_maps(data: &[u8], out: &mut [(usize, usize); MAX_REGIONS]) -> usize {
    let mut count = 0;

    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() || count >= MAX_REGIONS {
            continue;
        }

        // Each line: "addr_start-addr_end perms offset dev ino[ pathname]\n"
        // We split into at most 6 fields; the 6th captures everything after
        // the inode (leading spaces + optional pathname).
        let mut fields = line.splitn(6, |&b| b == b' ');

        let addr_field = match fields.next() {
            Some(f) if !f.is_empty() => f,
            _ => continue,
        };
        let perm_field = match fields.next() {
            Some(f) => f,
            None => continue,
        };
        // Skip offset, dev, ino fields.
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        // The 6th field is the rest of the line after the 5th space.  After
        // trimming ASCII whitespace from the left we get the pathname (or empty
        // for anonymous pages).
        let name = fields.next().map(|f| f.trim_ascii_start()).unwrap_or(b"");

        // Only `rw-p` (private, read-write, non-exec) regions.
        if perm_field.len() < 4
            || perm_field[0] != b'r'
            || perm_field[1] != b'w'
            || perm_field[2] != b'-'
            || perm_field[3] != b'p'
        {
            continue;
        }

        // Only target the explicit `[heap]` region (the brk-based allocator
        // heap).  Anonymous pages are excluded because in Linux kernels ≥ 4.5
        // thread stacks are no longer labeled `[stack:N]` — they appear as
        // plain anonymous r/w mappings, indistinguishable from allocator arenas.
        // Protecting those would mprotect live thread stacks and cause SIGSEGV.
        if name != b"[heap]" {
            continue;
        }

        // Parse "start-end" hex addresses.
        let dash = match addr_field.iter().position(|&b| b == b'-') {
            Some(i) => i,
            None => continue,
        };
        let start = parse_hex(&addr_field[..dash]);
        let end = parse_hex(&addr_field[dash + 1..]);
        if end <= start {
            continue;
        }

        out[count] = (start, end);
        count += 1;
    }

    count
}

/// Parse an ASCII-hex byte string into a `usize`.
///
/// Returns `0` on the first invalid character.
fn parse_hex(s: &[u8]) -> usize {
    let mut v = 0usize;
    for &b in s {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as usize,
            b'a'..=b'f' => (b - b'a' + 10) as usize,
            b'A'..=b'F' => (b - b'A' + 10) as usize,
            _ => return 0,
        };
        v = v.wrapping_mul(16).wrapping_add(digit);
    }
    v
}

// ---------------------------------------------------------------------------
// Shared sleep primitive
// ---------------------------------------------------------------------------

/// Sleep via `nanosleep(2)` — pure syscall, no heap access.
fn nanosleep(secs: libc::c_long, nsecs: libc::c_long) {
    let req = libc::timespec { tv_sec: secs, tv_nsec: nsecs };
    let mut rem = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: both timespec values are valid stack-allocated structs.
    unsafe { libc::nanosleep(&req, &mut rem) };
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // --- parse_hex ---

    #[test]
    fn parse_hex_lowercase() {
        assert_eq!(parse_hex(b"7f1234abcdef"), 0x7f1234abcdef_usize);
    }

    #[test]
    fn parse_hex_uppercase() {
        assert_eq!(parse_hex(b"FF"), 255);
    }

    #[test]
    fn parse_hex_zero() {
        assert_eq!(parse_hex(b"0"), 0);
    }

    #[test]
    fn parse_hex_invalid_char_returns_zero() {
        assert_eq!(parse_hex(b"zz"), 0);
        assert_eq!(parse_hex(b""), 0);
        assert_eq!(parse_hex(b"0x10"), 0); // 'x' is invalid
    }

    // --- parse_maps ---

    const SAMPLE_MAPS: &[u8] = b"\
7f0010000000-7f0010200000 rw-p 00000000 00:00 0        [heap]\n\
7f0020000000-7f0020100000 rw-p 00000000 00:00 0        \n\
7f0030000000-7f0030100000 r--p 00000000 fd:01 1234     /usr/lib/libfoo.so\n\
7f0040000000-7f0040100000 rw-s 00000000 fd:01 5678     /tmp/shmem\n\
7f0050000000-7f0050100000 rwxp 00000000 00:00 0        \n\
7f0060000000-7f0060100000 rw-p 00000000 00:00 0        [stack]\n\
7f0070000000-7f0070100000 rw-p 00000000 00:00 0        [stack:1234]\n\
";

    #[test]
    fn parse_maps_includes_only_heap() {
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(SAMPLE_MAPS, &mut out);
        // Only the [heap] region; anonymous pages are excluded to avoid
        // mprotecting thread stacks (see module-level safety note).
        assert_eq!(n, 1, "expected only [heap] region");
        assert_eq!(out[0], (0x7f0010000000, 0x7f0010200000));
    }

    #[test]
    fn parse_maps_excludes_anonymous_rw() {
        // Anonymous rw-p pages are excluded because they may be thread stacks.
        let input = b"7f0020000000-7f0020100000 rw-p 00000000 00:00 0 \n";
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(input, &mut out);
        assert_eq!(n, 0);
    }

    #[test]
    fn parse_maps_excludes_exec_pages() {
        let input = b"7f0050000000-7f0050100000 rwxp 00000000 00:00 0 \n";
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(input, &mut out);
        assert_eq!(n, 0);
    }

    #[test]
    fn parse_maps_excludes_shared_mappings() {
        let input = b"7f0040000000-7f0040100000 rw-s 00000000 fd:01 5678 /tmp/shmem\n";
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(input, &mut out);
        assert_eq!(n, 0);
    }

    #[test]
    fn parse_maps_excludes_stack() {
        let input = b"7f0060000000-7f0060100000 rw-p 00000000 00:00 0 [stack]\n";
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(input, &mut out);
        assert_eq!(n, 0);
    }

    #[test]
    fn parse_maps_handles_empty_input() {
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(b"", &mut out);
        assert_eq!(n, 0);
    }

    #[test]
    fn parse_maps_caps_at_max_regions() {
        // Build a maps blob with MAX_REGIONS + 5 valid heap entries.
        let mut input = Vec::new();
        for i in 0..(MAX_REGIONS + 5) {
            let base: u64 = 0x7f0000000000 + (i as u64) * 0x0001_0000;
            let top = base + 0x1000;
            input.extend_from_slice(
                format!("{base:012x}-{top:012x} rw-p 00000000 00:00 0 [heap]\n").as_bytes(),
            );
        }
        let mut out = [(0usize, 0usize); MAX_REGIONS];
        let n = parse_maps(&input, &mut out);
        assert_eq!(n, MAX_REGIONS);
    }

    // --- /proc/self/status 线程数解析 ---

    #[test]
    fn parse_threads_field_single_thread() {
        let sample = b"Name:\tphantom\nThreads:\t1\nSigQ:\t0/1234\n";
        assert_eq!(parse_threads_field(sample), Some(1));
    }

    #[test]
    fn parse_threads_field_multi_thread() {
        let sample = b"Name:\tphantom\nThreads:\t3\n";
        assert_eq!(parse_threads_field(sample), Some(3));
    }

    #[test]
    fn parse_threads_field_missing_returns_none() {
        assert_eq!(parse_threads_field(b"Name:\tphantom\n"), None);
    }

    #[test]
    fn parse_threads_field_malformed_returns_none() {
        assert_eq!(parse_threads_field(b"Threads:\tabc\n"), None);
        assert_eq!(parse_threads_field(b"Threads:\t\n"), None);
    }

    #[test]
    fn process_thread_count_is_positive() {
        let count = process_thread_count();
        assert!(count.is_some_and(|n| n >= 1), "expected readable thread count, got {count:?}");
    }

    // --- SleepMode ---

    #[test]
    fn sleep_mode_round_trip() {
        assert_eq!(SleepMode::parse("plain"), Some(SleepMode::Plain));
        assert_eq!(SleepMode::parse("mprotect"), Some(SleepMode::Mprotect));
        assert_eq!(SleepMode::parse("bogus"), None);
        assert_eq!(SleepMode::Plain.as_str(), "plain");
        assert_eq!(SleepMode::Mprotect.as_str(), "mprotect");
    }

    #[test]
    fn sleep_mode_default_is_mprotect() {
        assert_eq!(SleepMode::default(), SleepMode::Mprotect);
    }

    // --- blocking_sleep smoke tests ---

    #[test]
    fn plain_sleep_zero_duration() {
        // Must not panic or hang.
        blocking_sleep(Duration::ZERO, SleepMode::Plain);
    }

    #[test]
    fn mprotect_sleep_completes() {
        // The Rust test harness runs each test in a spawned thread while the
        // main harness thread stays alive.  That harness thread may access
        // heap-allocated data at any time, so calling mprotect(PROT_NONE) on
        // the `[heap]` region from a test thread races with it and can
        // SIGSEGV.
        //
        // We isolate the mprotect cycle in a fork'd child process.  After
        // fork the child is single-threaded (POSIX guarantee), so no other
        // thread can touch the heap during the protection window.
        //
        // SAFETY: We only call async-signal-safe functions (mprotect,
        // nanosleep, _exit, open, read, close) in the child.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork() failed");

        if pid == 0 {
            // --- child (single-threaded) ---
            let before: Vec<u8> = vec![0xAA; 16];
            blocking_sleep(Duration::from_millis(1), SleepMode::Mprotect);
            // If the heap was not restored this access would SIGSEGV.
            if before[0] != 0xAA {
                unsafe { libc::_exit(1) };
            }
            unsafe { libc::_exit(0) };
        }

        // --- parent: wait for child ---
        let mut status: libc::c_int = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "child exited abnormally (status={status:#x}); mprotect sleep cycle likely faulted",
        );
    }
}
