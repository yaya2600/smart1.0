// Tests for the COFF/BOF loader.  Included as `mod tests` from `coffeeldr.rs`.
//
// `super::*` gives access to all public items re-exported from `coffeeldr`
// (BofResult, BofCallback, BofContext, constants, etc.).
// The beacon API functions live in `beacon_api` and are imported explicitly.

use super::*;
use crate::beacon_api::{
    beacon_cleanup_process, beacon_data_extract, beacon_data_int, beacon_data_length,
    beacon_data_parse, beacon_data_short, beacon_get_spawn_to, beacon_output, bof_beacon_printf,
    resolve_beacon_api, sl_job_stop_requested, to_wide_char,
};
use crate::bof_context::{BOF_CONTEXT_TLS, BOF_OUTPUT_TLS};

#[test]
fn empty_object_returns_could_not_run() {
    let result = coffee_execute("go", &[], &[], false);
    assert_eq!(result.callbacks.len(), 1);
    assert_eq!(result.callbacks[0].callback_type, BOF_COULD_NOT_RUN);
}

#[test]
fn garbage_object_returns_could_not_run() {
    let garbage = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00, 0x00, 0x00];
    let result = coffee_execute("go", &garbage, &[], false);
    assert_eq!(result.callbacks.len(), 1);
    assert_eq!(result.callbacks[0].callback_type, BOF_COULD_NOT_RUN);
}

// COFF with wrong machine type (i386 = 0x14c instead of AMD64 = 0x8664)
#[test]
fn wrong_machine_type_returns_could_not_run() {
    let mut coff = vec![0u8; 20]; // minimal COFF header
    // Machine = 0x014C (i386)
    coff[0] = 0x4C;
    coff[1] = 0x01;
    let result = coffee_execute("go", &coff, &[], false);
    assert_eq!(result.callbacks.len(), 1);
    assert_eq!(result.callbacks[0].callback_type, BOF_COULD_NOT_RUN);
}

#[cfg(not(windows))]
#[test]
fn non_windows_always_returns_could_not_run() {
    let result = coffee_execute("go", &[0u8; 100], &[], false);
    assert_eq!(result.callbacks.len(), 1);
    assert_eq!(result.callbacks[0].callback_type, BOF_COULD_NOT_RUN);
}

#[cfg(not(windows))]
#[test]
fn threaded_non_windows_stub_returns_none() {
    let result = coffee_execute_threaded(
        "go".to_string(),
        vec![0u8; 20],
        vec![],
        new_bof_output_queue(),
        42,
        BofContext { spawn64: None, spawn32: None },
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        None,
    );
    assert!(result.is_none());
}

/// Regression test: spawn context carried into a new thread is visible to
/// Beacon API callbacks (`BeaconGetSpawnTo`) running on that thread.
///
/// This exercises the exact pattern used by `bof_thread_entry` — the
/// context is installed on entry to the BOF thread, not on the dispatching
/// thread — verifying that threaded BOFs no longer see a null context.
#[test]
#[allow(unsafe_code)]
fn threaded_bof_spawn_context_visible_in_new_thread() {
    let path64: Vec<u16> = "C:\\Windows\\System32\\rundll32.exe\0".encode_utf16().collect();
    let ctx = BofContext { spawn64: Some(path64.clone()), spawn32: None };

    // Confirm no context is set on the current thread before we begin.
    clear_bof_context();

    let handle = std::thread::spawn(move || {
        // Simulate what bof_thread_entry does: install the context on this
        // thread before executing any BOF callbacks.
        set_bof_context(&ctx);

        let mut buf = vec![0u8; 512];
        // SAFETY: buf is valid and large enough for the path.
        unsafe { beacon_get_spawn_to(0, buf.as_mut_ptr(), buf.len() as i32) };

        clear_bof_context();

        // Return the bytes so the parent thread can inspect them.
        buf
    });

    let buf = handle.join().expect("thread panicked");

    // Verify the UTF-16LE spawn path was returned correctly.
    let byte_len = path64.len() * 2;
    let copied: Vec<u16> =
        (0..path64.len()).map(|i| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]])).collect();
    assert_eq!(copied, path64);
    // Bytes beyond the path must be zero.
    assert!(buf[byte_len..].iter().all(|&b| b == 0));
}

#[test]
fn new_bof_output_queue_starts_empty() {
    let queue = new_bof_output_queue();
    let guard = queue.lock().expect("lock");
    assert!(guard.is_empty());
}

#[test]
fn bof_output_queue_can_push_and_drain() {
    let queue = new_bof_output_queue();

    // Simulate a background thread pushing callbacks
    {
        let mut guard = queue.lock().expect("lock");
        guard.push(BofCallback {
            callback_type: BOF_RAN_OK,
            payload: vec![1, 2, 3],
            request_id: 7,
        });
        guard.push(BofCallback {
            callback_type: BOF_CALLBACK_OUTPUT,
            payload: vec![4, 5],
            request_id: 7,
        });
    }

    // Drain (take) the callbacks
    let drained = std::mem::take(&mut *queue.lock().expect("lock"));
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].callback_type, BOF_RAN_OK);
    assert_eq!(drained[1].callback_type, BOF_CALLBACK_OUTPUT);

    // Queue should be empty after drain
    assert!(queue.lock().expect("lock").is_empty());
}

#[test]
fn bof_output_queue_is_thread_safe() {
    let queue = new_bof_output_queue();
    let queue_clone = queue.clone();

    let handle = std::thread::spawn(move || {
        let mut guard = queue_clone.lock().expect("lock");
        guard.push(BofCallback {
            callback_type: BOF_CALLBACK_OUTPUT,
            payload: b"hello from thread".to_vec(),
            request_id: 99,
        });
    });

    handle.join().expect("thread join");

    let guard = queue.lock().expect("lock");
    assert_eq!(guard.len(), 1);
    assert_eq!(guard[0].payload, b"hello from thread");
    assert_eq!(guard[0].request_id, 99);
}

#[test]
fn bof_callback_preserves_request_id() {
    let cb = BofCallback { callback_type: BOF_RAN_OK, payload: vec![], request_id: 0xDEAD };
    assert_eq!(cb.request_id, 0xDEAD);
}

#[test]
fn bof_output_queue_preserves_request_id_across_drain() {
    let queue = new_bof_output_queue();
    let task_id: u32 = 42;

    {
        let mut guard = queue.lock().expect("lock");
        guard.push(BofCallback {
            callback_type: BOF_CALLBACK_OUTPUT,
            payload: b"output data".to_vec(),
            request_id: task_id,
        });
        guard.push(BofCallback {
            callback_type: BOF_RAN_OK,
            payload: Vec::new(),
            request_id: task_id,
        });
    }

    let drained = std::mem::take(&mut *queue.lock().expect("lock"));
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].request_id, task_id);
    assert_eq!(drained[1].request_id, task_id);
}

// ── Beacon data-parsing API tests ──────────────────────────────────

/// Helper: build a BOF argument buffer with a 4-byte length prefix
/// followed by the given payload.
fn make_arg_buf(payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_parse_initialises_parser() {
    // Build buffer: 4-byte prefix + 8 bytes of payload
    let payload = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe {
        beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32);
    }
    let parser = unsafe { parser.assume_init() };

    assert_eq!(parser.original, buf.as_ptr());
    assert_eq!(parser.buffer, unsafe { buf.as_ptr().add(4) });
    assert_eq!(parser.length, payload.len() as i32);
    assert_eq!(parser.size, payload.len() as i32);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_int_reads_le_u32() {
    // Payload: two 32-bit little-endian integers
    let mut payload = Vec::new();
    payload.extend_from_slice(&42u32.to_le_bytes());
    payload.extend_from_slice(&0xDEADBEEFu32.to_le_bytes());
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let v1 = unsafe { beacon_data_int(&mut parser) };
    assert_eq!(v1, 42);

    let v2 = unsafe { beacon_data_int(&mut parser) };
    assert_eq!(v2, 0xDEADBEEFu32 as i32);

    assert_eq!(parser.length, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_int_returns_zero_when_exhausted() {
    // Only 2 bytes of payload — not enough for a 32-bit read.
    let buf = make_arg_buf(&[0xAA, 0xBB]);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let v = unsafe { beacon_data_int(&mut parser) };
    assert_eq!(v, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_short_reads_le_u16() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1234u16.to_le_bytes());
    payload.extend_from_slice(&0xBEEFu16.to_le_bytes());
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    assert_eq!(unsafe { beacon_data_short(&mut parser) }, 1234);
    assert_eq!(unsafe { beacon_data_short(&mut parser) }, 0xBEEFu16 as i16);
    assert_eq!(parser.length, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_short_returns_zero_when_exhausted() {
    // 1 byte payload — not enough for a 16-bit read.
    let buf = make_arg_buf(&[0xFF]);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    assert_eq!(unsafe { beacon_data_short(&mut parser) }, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_reads_length_prefixed_blob() {
    // Payload: length-prefixed string "hello"
    let hello = b"hello";
    let mut payload = Vec::new();
    payload.extend_from_slice(&(hello.len() as u32).to_le_bytes());
    payload.extend_from_slice(hello);
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let mut out_size: i32 = 0;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(!ptr.is_null());
    assert_eq!(out_size, hello.len() as i32);
    let extracted = unsafe { std::slice::from_raw_parts(ptr, out_size as usize) };
    assert_eq!(extracted, hello);
    assert_eq!(parser.length, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_with_null_size_out() {
    let data = b"ab";
    let mut payload = Vec::new();
    payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
    payload.extend_from_slice(data);
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    // Pass null for size_out — should not crash.
    let ptr = unsafe { beacon_data_extract(&mut parser, std::ptr::null_mut()) };
    assert!(!ptr.is_null());
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_returns_null_when_exhausted() {
    // Empty payload — not enough for 4-byte length prefix.
    let buf = make_arg_buf(&[]);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let mut out_size: i32 = -1;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(ptr.is_null());
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_rejects_overlong_length_prefix() {
    // Payload has a 4-byte length prefix claiming 100 bytes, but only 3 bytes follow.
    let mut payload = Vec::new();
    payload.extend_from_slice(&100u32.to_le_bytes()); // length = 100
    payload.extend_from_slice(b"abc"); // only 3 bytes
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };
    let length_before = parser.length;

    let mut out_size: i32 = -1;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(ptr.is_null(), "overlong length must return null");
    // Parser state must be unchanged (safe state).
    assert_eq!(parser.length, length_before, "parser.length must not change on reject");
    assert_eq!(out_size, -1, "size_out must not be written on reject");
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_rejects_negative_length_prefix() {
    // Payload with 0xFFFFFFFF which is -1 as i32.
    let mut payload = Vec::new();
    payload.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // -1 as i32
    payload.extend_from_slice(b"data");
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };
    let length_before = parser.length;

    let mut out_size: i32 = -1;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(ptr.is_null(), "negative length must return null");
    assert_eq!(parser.length, length_before, "parser.length must not change on reject");
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_rejects_length_equal_to_remaining_plus_one() {
    // Exactly one byte more than available after the length prefix.
    let actual_data = b"hi";
    let mut payload = Vec::new();
    // Claim 3 bytes but only 2 follow.
    payload.extend_from_slice(&3u32.to_le_bytes());
    payload.extend_from_slice(actual_data);
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let ptr = unsafe { beacon_data_extract(&mut parser, std::ptr::null_mut()) };
    assert!(ptr.is_null(), "length exceeding remaining by 1 must return null");
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_accepts_exact_fit() {
    // Length prefix exactly matches remaining data — should succeed.
    let data = b"exact";
    let mut payload = Vec::new();
    payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
    payload.extend_from_slice(data);
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let mut out_size: i32 = 0;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(!ptr.is_null(), "exact-fit length must succeed");
    assert_eq!(out_size, data.len() as i32);
    assert_eq!(parser.length, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_extract_zero_length_returns_valid_ptr() {
    // A zero-length blob is valid — should return a non-null pointer.
    let mut payload = Vec::new();
    payload.extend_from_slice(&0u32.to_le_bytes()); // length = 0
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    let mut out_size: i32 = -1;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut out_size) };
    assert!(!ptr.is_null(), "zero-length extract must return valid pointer");
    assert_eq!(out_size, 0);
    assert_eq!(parser.length, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_length_returns_remaining() {
    let payload = [0u8; 10];
    let buf = make_arg_buf(&payload);

    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    assert_eq!(unsafe { beacon_data_length(&mut parser) }, 10);
    // Consume 4 bytes
    let _ = unsafe { beacon_data_int(&mut parser) };
    assert_eq!(unsafe { beacon_data_length(&mut parser) }, 6);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_mixed_reads() {
    // Build a complex buffer: short(5) + int(100) + extract("test")
    let mut payload = Vec::new();
    payload.extend_from_slice(&5u16.to_le_bytes()); // short
    payload.extend_from_slice(&100u32.to_le_bytes()); // int
    let test_data = b"test";
    payload.extend_from_slice(&(test_data.len() as u32).to_le_bytes());
    payload.extend_from_slice(test_data); // extract

    let buf = make_arg_buf(&payload);
    let mut parser = std::mem::MaybeUninit::<DataParser>::uninit();
    unsafe { beacon_data_parse(parser.as_mut_ptr(), buf.as_ptr(), buf.len() as i32) };
    let mut parser = unsafe { parser.assume_init() };

    assert_eq!(unsafe { beacon_data_short(&mut parser) }, 5);
    assert_eq!(unsafe { beacon_data_int(&mut parser) }, 100);
    let mut sz: i32 = 0;
    let ptr = unsafe { beacon_data_extract(&mut parser, &mut sz) };
    assert_eq!(sz, 4);
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr, sz as usize) }, b"test");
    assert_eq!(unsafe { beacon_data_length(&mut parser) }, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_parse_null_parser_does_not_crash() {
    unsafe { beacon_data_parse(std::ptr::null_mut(), [0u8; 8].as_ptr(), 8) };
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_int_null_parser_returns_zero() {
    assert_eq!(unsafe { beacon_data_int(std::ptr::null_mut()) }, 0);
}

#[test]
#[allow(unsafe_code)]
fn beacon_data_length_null_parser_returns_zero() {
    assert_eq!(unsafe { beacon_data_length(std::ptr::null_mut()) }, 0);
}

// ── Beacon output API tests ────────────────────────────────────────

#[test]
#[allow(unsafe_code)]
fn beacon_output_appends_to_tls_buffer() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    let data = b"hello world";
    unsafe { beacon_output(0, data.as_ptr(), data.len() as i32) };

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));

    assert_eq!(buf, b"hello world");
}

#[test]
#[allow(unsafe_code)]
fn beacon_output_null_data_is_noop() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    unsafe { beacon_output(0, std::ptr::null(), 10) };

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));

    assert!(buf.is_empty());
}

#[test]
#[allow(unsafe_code)]
fn beacon_printf_captures_plain_string() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    let fmt = b"test output\0";
    unsafe { bof_beacon_printf(0, fmt.as_ptr()) };

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));

    assert_eq!(buf, b"test output");
}

/// Regression test: `BeaconPrintf("pid=%d", pid)` must produce
/// the formatted value, not the literal `%d`.
#[test]
#[allow(unsafe_code)]
fn beacon_printf_formats_int_placeholder() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    let fmt = b"pid=%d\0";
    unsafe { bof_beacon_printf(0, fmt.as_ptr(), 42i32) };

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));
    assert_eq!(std::str::from_utf8(&buf).ok(), Some("pid=42"));
}

/// Regression test: `BeaconPrintf("name=%s addr=0x%x", name, addr)`.
#[test]
#[allow(unsafe_code)]
fn beacon_printf_formats_string_and_hex() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    let fmt = b"name=%s addr=0x%x\0";
    let name = b"explorer.exe\0";
    unsafe {
        bof_beacon_printf(0, fmt.as_ptr(), name.as_ptr(), 0xDEADu32);
    }

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));
    assert_eq!(std::str::from_utf8(&buf).ok(), Some("name=explorer.exe addr=0xdead"),);
}

/// Regression test: `%%` literal percent.
#[test]
#[allow(unsafe_code)]
fn beacon_printf_formats_percent_literal() {
    let mut buf: Vec<u8> = Vec::new();
    BOF_OUTPUT_TLS.with(|cell| cell.set(&mut buf as *mut Vec<u8>));

    let fmt = b"100%%\0";
    unsafe { bof_beacon_printf(0, fmt.as_ptr()) };

    BOF_OUTPUT_TLS.with(|cell| cell.set(std::ptr::null_mut()));
    assert_eq!(std::str::from_utf8(&buf).ok(), Some("100%"));
}

// ── toWideChar tests ───────────────────────────────────────────────

#[test]
#[allow(unsafe_code)]
fn to_wide_char_converts_ascii() {
    let src = b"Hi\0";
    let mut dst = [0u16; 4];
    let result = unsafe { to_wide_char(src.as_ptr(), dst.as_mut_ptr(), 4) };
    assert_eq!(result, 1); // TRUE
    assert_eq!(dst[0], b'H' as u16);
    assert_eq!(dst[1], b'i' as u16);
    assert_eq!(dst[2], 0);
}

#[test]
#[allow(unsafe_code)]
fn to_wide_char_null_returns_zero() {
    let mut dst = [0u16; 4];
    assert_eq!(unsafe { to_wide_char(std::ptr::null(), dst.as_mut_ptr(), 4) }, 0);
    assert_eq!(unsafe { to_wide_char(b"x\0".as_ptr(), std::ptr::null_mut(), 4) }, 0);
}

// ── resolve_beacon_api tests ───────────────────────────────────────

#[test]
fn resolve_beacon_api_known_symbols() {
    assert!(resolve_beacon_api("__imp_BeaconDataParse").is_some());
    assert!(resolve_beacon_api("__imp_BeaconDataInt").is_some());
    assert!(resolve_beacon_api("__imp_BeaconDataShort").is_some());
    assert!(resolve_beacon_api("__imp_BeaconDataExtract").is_some());
    assert!(resolve_beacon_api("__imp_BeaconDataLength").is_some());
    assert!(resolve_beacon_api("__imp_BeaconOutput").is_some());
    assert!(resolve_beacon_api("__imp_BeaconPrintf").is_some());
    assert!(resolve_beacon_api("__imp_BeaconGetSpawnTo").is_some());
    assert!(resolve_beacon_api("__imp_BeaconSpawnTemporaryProcess").is_some());
    assert!(resolve_beacon_api("__imp_BeaconInjectProcess").is_some());
    assert!(resolve_beacon_api("__imp_BeaconInjectTemporaryProcess").is_some());
    assert!(resolve_beacon_api("__imp_BeaconCleanupProcess").is_some());
    assert!(resolve_beacon_api("__imp_BeaconIsAdmin").is_some());
    assert!(resolve_beacon_api("__imp_BeaconUseToken").is_some());
    assert!(resolve_beacon_api("__imp_BeaconRevertToken").is_some());
    assert!(resolve_beacon_api("__imp_toWideChar").is_some());
    // 本项目桥接导出：名字不以 Beacon 开头，但走同一张函数指针表。
    assert!(resolve_beacon_api("__imp_SlJobStopRequested").is_some());
}

#[test]
fn resolve_beacon_api_unknown_returns_none() {
    assert!(resolve_beacon_api("__imp_BeaconInformation").is_none());
    assert!(resolve_beacon_api("not_a_beacon_api").is_none());
    // 没有 `__imp_` 前缀的名字一律拒绝：链接器生成的重定位名必带该前缀，
    // 放行裸名会让未知符号被误判成已实现。
    assert!(resolve_beacon_api("SlJobStopRequested").is_none());
}

// ── BOF 停止标志 / SlJobStopRequested 测试 ────────────────────────────

#[test]
fn bof_stop_requested_is_false_by_default() {
    clear_bof_stop_flag();
    assert!(!bof_stop_requested());
}

#[test]
#[allow(unsafe_code)]
fn bof_stop_flag_roundtrip() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let flag = AtomicBool::new(false);
    set_bof_stop_flag(&flag);
    assert!(!bof_stop_requested());
    flag.store(true, Ordering::SeqCst);
    assert!(bof_stop_requested());
    clear_bof_stop_flag();
    assert!(!bof_stop_requested());
    // 清除后即使原标志仍为 true，也不应再被读到（指针已置空）。
    flag.store(true, Ordering::SeqCst);
    assert!(!bof_stop_requested());
}

#[test]
#[allow(unsafe_code)]
fn sl_job_stop_requested_maps_flag_to_int() {
    use std::sync::atomic::{AtomicBool, Ordering};
    clear_bof_stop_flag();
    // SAFETY: 纯函数调用，无指针参数。
    assert_eq!(unsafe { sl_job_stop_requested() }, 0);
    let flag = AtomicBool::new(true);
    set_bof_stop_flag(&flag);
    assert_eq!(unsafe { sl_job_stop_requested() }, 1);
    flag.store(false, Ordering::SeqCst);
    assert_eq!(unsafe { sl_job_stop_requested() }, 0);
    clear_bof_stop_flag();
}

#[test]
fn resolve_beacon_api_returns_distinct_addresses() {
    let addrs: Vec<u64> = [
        "__imp_BeaconDataParse",
        "__imp_BeaconDataInt",
        "__imp_BeaconDataShort",
        "__imp_BeaconDataExtract",
        "__imp_BeaconDataLength",
        "__imp_BeaconOutput",
        "__imp_BeaconPrintf",
        "__imp_BeaconGetSpawnTo",
        "__imp_BeaconSpawnTemporaryProcess",
        "__imp_BeaconInjectProcess",
        "__imp_BeaconInjectTemporaryProcess",
        "__imp_BeaconCleanupProcess",
        "__imp_BeaconIsAdmin",
        "__imp_BeaconUseToken",
        "__imp_BeaconRevertToken",
        "__imp_toWideChar",
        "__imp_SlJobStopRequested",
    ]
    .iter()
    .map(|s| resolve_beacon_api(s).expect("known"))
    .collect();

    // All addresses should be non-zero and unique.
    for &a in &addrs {
        assert_ne!(a, 0);
    }
    let unique: std::collections::HashSet<u64> = addrs.iter().copied().collect();
    assert_eq!(unique.len(), addrs.len());
}

// ── BofContext / spawn config tests ───────────────────────────────────

#[test]
fn bof_context_set_and_clear() {
    let ctx = BofContext {
        spawn64: Some(vec![b'C' as u16, b':' as u16, b'\\' as u16, 0]),
        spawn32: None,
    };
    set_bof_context(&ctx);
    BOF_CONTEXT_TLS.with(|cell| assert!(!cell.get().is_null()));
    clear_bof_context();
    BOF_CONTEXT_TLS.with(|cell| assert!(cell.get().is_null()));
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_copies_64bit_path() {
    let path: Vec<u16> = "C:\\Windows\\System32\\rundll32.exe\0".encode_utf16().collect();
    let ctx = BofContext { spawn64: Some(path.clone()), spawn32: None };
    set_bof_context(&ctx);

    let mut buf = vec![0u8; 256];
    unsafe { beacon_get_spawn_to(0, buf.as_mut_ptr(), buf.len() as i32) };

    clear_bof_context();

    // Verify the UTF-16LE bytes were copied.
    let byte_len = path.len() * 2;
    let copied: Vec<u16> =
        (0..path.len()).map(|i| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]])).collect();
    assert_eq!(copied, path);
    // Rest of buffer should be zero.
    assert!(buf[byte_len..].iter().all(|&b| b == 0));
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_copies_32bit_path() {
    let path: Vec<u16> = "C:\\Windows\\SysWOW64\\rundll32.exe\0".encode_utf16().collect();
    let ctx = BofContext { spawn64: None, spawn32: Some(path.clone()) };
    set_bof_context(&ctx);

    let mut buf = vec![0u8; 256];
    unsafe { beacon_get_spawn_to(1, buf.as_mut_ptr(), buf.len() as i32) };

    clear_bof_context();

    let copied: Vec<u16> =
        (0..path.len()).map(|i| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]])).collect();
    assert_eq!(copied, path);
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_no_context_is_noop() {
    clear_bof_context();
    let mut buf = vec![0xFFu8; 16];
    unsafe { beacon_get_spawn_to(0, buf.as_mut_ptr(), buf.len() as i32) };
    // Buffer unchanged.
    assert!(buf.iter().all(|&b| b == 0xFF));
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_null_buffer_is_noop() {
    let ctx = BofContext { spawn64: Some(vec![b'A' as u16, 0]), spawn32: None };
    set_bof_context(&ctx);
    // Should not crash.
    unsafe { beacon_get_spawn_to(0, std::ptr::null_mut(), 256) };
    clear_bof_context();
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_buffer_too_small_is_noop() {
    let path: Vec<u16> = "C:\\long\\path.exe\0".encode_utf16().collect();
    let ctx = BofContext { spawn64: Some(path), spawn32: None };
    set_bof_context(&ctx);

    let mut buf = vec![0xFFu8; 4]; // too small
    unsafe { beacon_get_spawn_to(0, buf.as_mut_ptr(), buf.len() as i32) };

    clear_bof_context();
    // Buffer unchanged — path didn't fit.
    assert!(buf.iter().all(|&b| b == 0xFF));
}

#[test]
#[allow(unsafe_code)]
fn beacon_get_spawn_to_no_path_configured_is_noop() {
    let ctx = BofContext { spawn64: None, spawn32: None };
    set_bof_context(&ctx);

    let mut buf = vec![0xFFu8; 16];
    unsafe { beacon_get_spawn_to(0, buf.as_mut_ptr(), buf.len() as i32) };

    clear_bof_context();
    assert!(buf.iter().all(|&b| b == 0xFF));
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_spawn_temporary_process_non_windows_returns_false() {
    let mut si = [0u8; 104]; // STARTUPINFOW size on 64-bit
    let mut pi = [0u8; 24]; // PROCESS_INFORMATION size on 64-bit
    let result = unsafe { beacon_spawn_temporary_process(0, 1, si.as_mut_ptr(), pi.as_mut_ptr()) };
    assert_eq!(result, 0);
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_inject_process_non_windows_is_noop() {
    // Should not crash.
    unsafe {
        beacon_inject_process(0, 1234, [0u8; 4].as_ptr(), 4, 0, std::ptr::null(), 0);
    }
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_inject_temporary_process_non_windows_is_noop() {
    let pi = [0u8; 24];
    unsafe {
        beacon_inject_temporary_process(pi.as_ptr(), [0u8; 4].as_ptr(), 4, 0, std::ptr::null(), 0);
    }
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_cleanup_process_non_windows_is_noop() {
    let mut pi = [0u8; 24];
    unsafe { beacon_cleanup_process(pi.as_mut_ptr()) };
}

#[test]
#[allow(unsafe_code)]
fn beacon_cleanup_process_null_is_noop() {
    unsafe { beacon_cleanup_process(std::ptr::null_mut()) };
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_is_admin_non_windows_returns_false() {
    assert_eq!(unsafe { beacon_is_admin() }, 0);
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_use_token_non_windows_returns_false() {
    assert_eq!(unsafe { beacon_use_token(0x1234) }, 0);
}

#[cfg(not(windows))]
#[test]
#[allow(unsafe_code)]
fn beacon_revert_token_non_windows_is_noop() {
    unsafe { beacon_revert_token() };
}

/// 真实产物回归：MSVC 编出来的 rportfwd.o 里带 `__ImageBase` 外部符号，还有
/// 一批 ADDR32NB（image-relative）重定位（.pdata/.xdata unwind 表）。加载器
/// 只要这两处有一样算错，要么在解析阶段报 BOF_SYMBOL_NOT_FOUND，要么执行时
/// 因 unwind 表位移错误直接崩。
///
/// 这里传空参数调用 rportfwd：它会以「参数不足」走 BeaconOutput 报错返回，
/// 只要回调里没有 BOF_SYMBOL_NOT_FOUND / BOF_COULD_NOT_RUN，就说明导入解析
/// 和重定位都已经走通。
#[cfg(windows)]
#[test]
fn rportfwd_object_resolves_imports_and_runs() {
    let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
    let result = coffee_execute("go", obj, &[], false);

    let missing: Vec<String> = result
        .callbacks
        .iter()
        .filter(|c| c.callback_type == BOF_SYMBOL_NOT_FOUND)
        .map(|c| String::from_utf8_lossy(&c.payload).to_string())
        .collect();
    assert!(missing.is_empty(), "unresolved imports: {missing:?}");
    assert!(
        !result.callbacks.iter().any(|c| c.callback_type == BOF_COULD_NOT_RUN),
        "loader refused to run the object: {:?}",
        result.callbacks.iter().map(|c| c.callback_type).collect::<Vec<_>>()
    );
}

/// 连续多次执行同一个真实 BOF：验证导出解析缓存、单块节映像分配与释放路径在
/// 重复调用下保持稳定（无符号丢失、无分配失败）。
#[cfg(windows)]
#[test]
fn rportfwd_object_repeated_execution_is_stable() {
    let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
    for run in 0..5 {
        let result = coffee_execute("go", obj, &[], false);
        assert!(
            !result.callbacks.iter().any(|c| {
                c.callback_type == BOF_SYMBOL_NOT_FOUND || c.callback_type == BOF_COULD_NOT_RUN
            }),
            "run {run} failed: {:?}",
            result.callbacks.iter().map(|c| c.callback_type).collect::<Vec<_>>()
        );
    }
}

/// image-backed 可用时，BOF 装载器的映像内存必须优先使用 MEM_IMAGE 视图
/// 而不是私有可执行内存或页文件段映射；释放后原地址回到 MEM_FREE。
#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn bof_image_memory_prefers_image_backed_section() {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };

    let memory = super::BofImageMemory::alloc(8192, 0).expect("BOF image memory");
    assert!(
        matches!(memory, super::BofImageMemory::ImageBacked(_)),
        "BOF loader must prefer image-backed memory when available"
    );
    let base = memory.base() as *const core::ffi::c_void;
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let queried =
        unsafe { VirtualQuery(base, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    assert_eq!(queried, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
    assert_eq!(info.Type, MEM_IMAGE, "BOF image memory must be MEM_IMAGE");
    drop(memory);
    let mut after: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let _ =
        unsafe { VirtualQuery(base, &mut after, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    assert_eq!(after.State, MEM_FREE, "BOF image memory must be unmapped on Drop");
}

/// image-backed 不可用时，必须回退到原来的 MEM_MAPPED 段映射，而不是私有页。
#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn bof_image_memory_falls_back_to_mapped_section() {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };

    let memory = super::with_forced_section_view(|| super::BofImageMemory::alloc(8192, 0))
        .expect("section fallback allocation");
    assert!(
        matches!(memory, super::BofImageMemory::Mapped(_)),
        "forced fallback must use MEM_MAPPED section view"
    );
    let base = memory.base() as *const core::ffi::c_void;
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    assert_ne!(
        unsafe { VirtualQuery(base, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) },
        0
    );
    assert_eq!(info.Type, MEM_MAPPED, "fallback view must be MEM_MAPPED");
    drop(memory);
    let mut after: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let _ =
        unsafe { VirtualQuery(base, &mut after, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    assert_eq!(after.State, MEM_FREE, "fallback view must be unmapped on Drop");
}

/// F7 profile=2 强制私有内存；profile=1 强制段映射；其它值按默认处理。
#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn bof_image_memory_respects_memory_alloc_profile() {
    use windows_sys::Win32::System::Memory::{
        MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };

    let private = super::BofImageMemory::alloc(8192, 2).expect("private profile allocation");
    assert!(matches!(private, super::BofImageMemory::Private(_)));
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    assert_ne!(
        unsafe {
            VirtualQuery(
                private.base().cast(),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        },
        0
    );
    assert_eq!(info.Type, MEM_PRIVATE, "profile 2 must force private memory");
    drop(private);

    let section = super::BofImageMemory::alloc(8192, 1).expect("section profile allocation");
    assert!(matches!(section, super::BofImageMemory::Mapped(_)));
    assert_ne!(
        unsafe {
            VirtualQuery(
                section.base().cast(),
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        },
        0
    );
    assert_eq!(info.Type, MEM_MAPPED, "profile 1 must force section view");
    drop(section);

    let default =
        super::BofImageMemory::alloc(8192, 99).expect("unknown profile falls back to default");
    assert!(
        matches!(default, super::BofImageMemory::ImageBacked(_) | super::BofImageMemory::Mapped(_)),
        "unknown profile must not force private allocation"
    );
}

/// 手动微基准：比较 image-backed 与 MEM_MAPPED 分配/释放的每轮开销。
#[cfg(windows)]
#[test]
#[ignore = "manual allocation benchmark"]
fn bof_image_backed_allocation_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;

    const ITERATIONS: usize = 20;
    let image_start = Instant::now();
    for _ in 0..ITERATIONS {
        let memory = super::BofImageMemory::alloc(8192, 0).expect("image-backed allocation");
        black_box(&memory);
        drop(memory);
    }
    let image_elapsed = image_start.elapsed();
    let section_start = Instant::now();
    for _ in 0..ITERATIONS {
        let memory = super::with_forced_section_view(|| super::BofImageMemory::alloc(8192, 0))
            .expect("section allocation");
        black_box(&memory);
        drop(memory);
    }
    let section_elapsed = section_start.elapsed();
    println!(
        "alloc benchmark: image {} us/op, section {} us/op ({} iterations each)",
        image_elapsed.as_micros() / ITERATIONS as u128,
        section_elapsed.as_micros() / ITERATIONS as u128,
        ITERATIONS
    );
}

/// F5 测试 spike：借用未使用的系统 DLL 映像区域，让真实 BOF 在 `MEM_IMAGE` 内
/// 完成装载和执行（其余路径仍保持默认的段映射）。
#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn bof_runs_from_module_backed_image() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryExW;
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};

    let candidates = ["winhttp.dll", "winmm.dll", "wldap32.dll", "netapi32.dll", "version.dll"];
    let mut loaded: *mut core::ffi::c_void = std::ptr::null_mut();
    for name in candidates {
        let wide: Vec<u16> = OsStr::new(name).encode_wide().chain(std::iter::once(0)).collect();
        if !crate::dynapi::get_module_handle_w(wide.as_ptr()).is_null() {
            continue;
        }
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x0000_0001) };
        if module.is_null() {
            continue;
        }
        if super::module_image_size(module.cast::<u8>()).unwrap_or(0) >= 64 * 1024 {
            loaded = module;
            break;
        }
        let _ = crate::dynapi::free_library(module);
    }
    assert!(!loaded.is_null(), "no unused sacrificial DLL with enough image space");

    let base = loaded.cast::<u8>();
    let obj = include_bytes!("../bofs/rportfwd/rportfwd.o");
    let result =
        super::with_module_backed_bof_image(base, || coffee_execute("go", obj, &[], false));

    let missing: Vec<String> = result
        .callbacks
        .iter()
        .filter(|c| c.callback_type == BOF_SYMBOL_NOT_FOUND)
        .map(|c| String::from_utf8_lossy(&c.payload).to_string())
        .collect();
    assert!(missing.is_empty(), "unresolved imports in module-backed BOF: {missing:?}");
    assert!(
        !result.callbacks.iter().any(|c| c.callback_type == BOF_COULD_NOT_RUN),
        "module-backed BOF refused to run: {:?}",
        result.callbacks.iter().map(|c| c.callback_type).collect::<Vec<_>>()
    );

    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let queried = unsafe {
        VirtualQuery(base.cast(), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
    };
    assert_ne!(queried, 0, "VirtualQuery on module-backed BOF image failed");
    assert_eq!(info.Type, MEM_IMAGE, "BOF image must remain module-backed (MEM_IMAGE)");

    // 不调用 FreeLibrary：被覆写的映像已经不能再安全卸载（module stomping
    // 的已知边界）。测试进程退出时由系统回收；此处只验证执行与 MEM_IMAGE。
}
