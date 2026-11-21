//! Shared types and thread-local context for BOF (Beacon Object File) execution.
//!
//! Extracted from `coffeeldr.rs`.  All public types and constants remain
//! re-exported from `coffeeldr` so existing callers need no changes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ─── BOF output queue ─────────────────────────────────────────────────────

/// Thread-safe queue for BOF callbacks produced by background threads.
///
/// Background BOF threads push their [`BofCallback`]s into this queue; the
/// agent main loop drains it each iteration and forwards the callbacks to the
/// teamserver, preserving the `InlineExecute` callback contract.
pub type BofOutputQueue = Arc<Mutex<Vec<BofCallback>>>;

/// Create a new, empty [`BofOutputQueue`].
pub fn new_bof_output_queue() -> BofOutputQueue {
    Arc::new(Mutex::new(Vec::new()))
}

// ─── BOF callback sub-types (agent → server) ───────────────────────────────

/// Standard output produced by the BOF (via `BeaconPrintf`/`BeaconOutput`).
pub const BOF_CALLBACK_OUTPUT: u32 = 0x00;
/// Error output produced by the BOF.
pub const BOF_CALLBACK_ERROR: u32 = 0x0d;
/// An unhandled exception occurred during BOF execution.
pub const BOF_EXCEPTION: u32 = 1;
/// A required DLL export symbol could not be resolved.
pub const BOF_SYMBOL_NOT_FOUND: u32 = 2;
/// The BOF ran to completion successfully.
pub const BOF_RAN_OK: u32 = 3;
/// The COFF loader could not start the BOF at all.
pub const BOF_COULD_NOT_RUN: u32 = 4;
/// 本项目扩展：`SlEmitChunk` 发出的分片结果（0x53，ASCII 'S'）。
///
/// Havoc 上游只用 0x00 / 0x0d / 1..=4，取一个不冲突的值。
pub const BOF_CALLBACK_CHUNK: u32 = 0x53;

/// Result of a BOF execution attempt.
#[derive(Debug)]
pub struct BofResult {
    /// Callback entries to send back to the teamserver.
    pub callbacks: Vec<BofCallback>,
}

/// A single BOF callback to be sent to the teamserver.
#[derive(Debug)]
pub struct BofCallback {
    /// One of the `BOF_*` constants.
    pub callback_type: u32,
    /// Payload bytes for this callback (type-specific encoding).
    pub payload: Vec<u8>,
    /// The originating request ID from the teamserver task that triggered this
    /// BOF execution.  Must be preserved so threaded callbacks can be correlated
    /// with the correct task on the teamserver side.
    pub request_id: u32,
}

// ─── Beacon API types and callbacks (Windows) ──────────────────────────────

/// Beacon data parser — matches the Havoc `datap` struct layout from
/// `payloads/Demon/include/core/ObjectApi.h`.
///
/// BOFs allocate this on their stack and pass it to `BeaconDataParse` /
/// `BeaconDataInt` / etc.  The layout must be ABI-compatible with the C
/// definition so that BOF object code can operate on it directly.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DataParser {
    /// Original buffer pointer (retained for the caller to free).
    pub original: *const u8,
    /// Current read cursor into the buffer.
    pub buffer: *const u8,
    /// Remaining bytes from `buffer` to end of data.
    pub length: i32,
    /// Total usable size (set once by `BeaconDataParse`).
    pub size: i32,
}

// Thread-local pointer to the `Vec<u8>` that collects BOF output for the
// current `coffee_execute` invocation.  Set before calling the BOF entry
// point and cleared afterward.
std::thread_local! {
    pub(crate) static BOF_OUTPUT_TLS: std::cell::Cell<*mut Vec<u8>> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
}

// ─── BOF spawn/token context (thread-local) ──────────────────────────────

/// Configuration context made available to Beacon API callbacks during BOF
/// execution.  Set via [`set_bof_context`] before calling [`coffee_execute`]
/// and cleared via [`clear_bof_context`] afterward.
#[derive(Clone)]
pub struct BofContext {
    /// 64-bit spawn-to path as UTF-16LE (including NUL terminator).
    pub spawn64: Option<Vec<u16>>,
    /// 32-bit spawn-to path as UTF-16LE (including NUL terminator).
    pub spawn32: Option<Vec<u16>>,
}

std::thread_local! {
    pub(crate) static BOF_CONTEXT_TLS: std::cell::Cell<*const BofContext> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// Install a [`BofContext`] for the current thread so that Beacon API
/// callbacks (`BeaconGetSpawnTo`, `BeaconSpawnTemporaryProcess`, etc.) can
/// access agent configuration during BOF execution.
///
/// The caller must ensure the referenced `BofContext` outlives the BOF
/// execution and call [`clear_bof_context`] afterward.
pub fn set_bof_context(ctx: &BofContext) {
    BOF_CONTEXT_TLS.with(|cell| cell.set(ctx as *const BofContext));
}

/// Remove the [`BofContext`] from the current thread.
pub fn clear_bof_context() {
    BOF_CONTEXT_TLS.with(|cell| cell.set(std::ptr::null()));
}

// ─── BOF 停止标志（线程局部） ─────────────────────────────────────────────

// 指向「当前 BOF 线程」的停止标志。由 `JobStore` 在注册线程化任务时交出，
// BOF 线程入口安装、执行结束前清除；同步执行的 BOF 从不安装，因此
// `SlJobStopRequested()` 恒返回 0，老 BOF 行为不变。
std::thread_local! {
    pub(crate) static BOF_STOP_FLAG_TLS: std::cell::Cell<*const AtomicBool> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// 为当前线程安装停止标志。
///
/// 这里只保存裸指针、不做引用计数，调用方必须保证标志的生命周期覆盖整段
/// BOF 执行：`coffee_execute_threaded` 把 `Arc<AtomicBool>` 放进线程参数，
/// 线程参数比 BOF 执行活得更久，所以指针在清除前始终有效。
pub fn set_bof_stop_flag(flag: &AtomicBool) {
    BOF_STOP_FLAG_TLS.with(|cell| cell.set(flag as *const AtomicBool));
}

/// 清除当前线程的停止标志。
pub fn clear_bof_stop_flag() {
    BOF_STOP_FLAG_TLS.with(|cell| cell.set(std::ptr::null()));
}

/// 操作员是否已请求停止当前 BOF 线程。
///
/// 没有安装标志（同步 BOF、非 BOF 线程）时返回 `false`，让 BOF 一直跑到
/// 自然结束。
#[allow(unsafe_code)]
pub fn bof_stop_requested() -> bool {
    let ptr = BOF_STOP_FLAG_TLS.with(|cell| cell.get());
    if ptr.is_null() {
        return false;
    }
    // SAFETY: 指针由 set_bof_stop_flag 安装，调用方保证其在清除前有效；
    // 对 AtomicBool 的并发读取本身是安全的。
    unsafe { (*ptr).load(Ordering::SeqCst) }
}

// ─── BOF 分片输出落点（线程局部） ─────────────────────────────────────────

/// `SlEmitChunk` 往哪里写：指向本次 BOF 线程共享的输出队列和任务号。
///
/// 用裸指针而不是 `Arc`，是为了和停止标志保持同一套部署方式：线程参数
/// （`BofThreadArgs`）持有队列的 `Arc`，生命周期覆盖整段 BOF 执行，
/// 这里只借用地址，不做引用计数。
pub struct BofChunkSink {
    /// 本次 BOF 的输出队列地址；由线程参数里的 `Arc` 保活。
    pub queue: *const BofOutputQueue,
    /// 本次 BOF 的任务号，分片回调必须带上才能和任务对上。
    pub request_id: u32,
}

// 指向当前线程分片落点的指针；同步执行的 BOF 不安装，`SlEmitChunk` 返回 -1。
std::thread_local! {
    pub(crate) static BOF_CHUNK_SINK_TLS: std::cell::Cell<*const BofChunkSink> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// 为当前线程安装分片落点。
///
/// 调用方必须保证 `sink` 及其内部的队列在清除前一直有效。
pub fn set_bof_chunk_sink(sink: &BofChunkSink) {
    BOF_CHUNK_SINK_TLS.with(|cell| cell.set(sink as *const BofChunkSink));
}

/// 清除当前线程的分片落点。
pub fn clear_bof_chunk_sink() {
    BOF_CHUNK_SINK_TLS.with(|cell| cell.set(std::ptr::null()));
}
