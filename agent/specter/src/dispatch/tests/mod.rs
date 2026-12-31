use super::*;
use red_cell_common::demon::{DemonPackage, PhantomPersistOp};

use std::path::PathBuf;

mod assembly;
mod config;
mod filesystem;
mod harvest;
mod inject;
mod kerberos;
mod persist;
mod process;
mod screenshot;
mod sleep;
mod token;
mod transfer;
mod uninstall;

// Re-export dispatch-internal items for submodules.
pub(super) use super::decode_utf16le_null;
pub(super) use super::parse_bytes_le;
pub(super) use super::parse_u32_le;
pub(super) use super::parse_u64_le;
pub(super) use super::write_ptr_be;
pub(super) use super::write_ptr_le;

// ── Helpers ──────────────────────────────────────────────────────────────

/// Build a LE-encoded u32 + u32 payload (used for CommandSleep tests).
pub(super) fn le_u32_pair(a: u32, b: u32) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&a.to_le_bytes());
    v.extend_from_slice(&b.to_le_bytes());
    v
}

/// Build a LE-encoded payload with a single u32 subcommand (for CommandFs/Proc).
pub(super) fn le_subcmd(subcmd: u32) -> Vec<u8> {
    subcmd.to_le_bytes().to_vec()
}

/// Build a LE length-prefixed UTF-16LE byte payload for a string.
pub(super) fn le_utf16le_payload(s: &str) -> Vec<u8> {
    let utf16: Vec<u8> =
        s.encode_utf16().chain(std::iter::once(0u16)).flat_map(|c| c.to_le_bytes()).collect();
    let mut v = Vec::new();
    v.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
    v.extend_from_slice(&utf16);
    v
}

/// Build a full Dir request payload (LE-encoded, matching the teamserver write order).
#[allow(clippy::too_many_arguments)]
pub(super) fn dir_request_payload(
    path: &str,
    subdirs: bool,
    files_only: bool,
    dirs_only: bool,
    list_only: bool,
    starts: &str,
    contains: &str,
    ends: &str,
) -> Vec<u8> {
    let mut v = le_subcmd(1); // Dir = 1
    v.extend_from_slice(&0u32.to_le_bytes()); // file_explorer = false
    v.extend_from_slice(&le_utf16le_payload(path));
    v.extend_from_slice(&(subdirs as u32).to_le_bytes());
    v.extend_from_slice(&(files_only as u32).to_le_bytes());
    v.extend_from_slice(&(dirs_only as u32).to_le_bytes());
    v.extend_from_slice(&(list_only as u32).to_le_bytes());
    v.extend_from_slice(&le_utf16le_payload(starts));
    v.extend_from_slice(&le_utf16le_payload(contains));
    v.extend_from_slice(&le_utf16le_payload(ends));
    v
}

/// 测试用最小“DLL”（只需要通过 agent 的 MZ 头校验）。
pub(super) const TEST_COM_STUB_DLL: &[u8] = b"MZ\x90\x00TEST-COM-STUB";

/// 测试构建下的缺省名称 spec；与 `TestPersistGuard` 使用的默认名保持一致。
pub(super) fn default_persist_spec() -> Vec<u8> {
    use super::persist::{
        DEFAULT_PS_MARKER, DEFAULT_RUN_VALUE_NAME, DEFAULT_SCT_NAME, DEFAULT_STARTUP_FILE_NAME,
        DEFAULT_STUB_DLL_NAME, DEFAULT_STUB_INI_NAME, PERSIST_TAG_COM_CLSID, PERSIST_TAG_DATA_DIR,
        PERSIST_TAG_PS_MARKER, PERSIST_TAG_RUN_VALUE, PERSIST_TAG_SCT_NAME,
        PERSIST_TAG_SERVICE_DISPLAY, PERSIST_TAG_SERVICE_NAME, PERSIST_TAG_STARTUP_FILE,
        PERSIST_TAG_STUB_DLL_NAME, PERSIST_TAG_STUB_INI_NAME, PERSIST_TAG_TASK_SYSTEM,
        PERSIST_TAG_TASK_USER,
    };
    // 测试默认值只存在于测试构建，生产构建必须由 master 下发完整的 12 个字段。
    persist_spec_bytes(&[
        (PERSIST_TAG_RUN_VALUE, DEFAULT_RUN_VALUE_NAME),
        (PERSIST_TAG_STARTUP_FILE, DEFAULT_STARTUP_FILE_NAME),
        (PERSIST_TAG_PS_MARKER, DEFAULT_PS_MARKER),
        (PERSIST_TAG_TASK_USER, "WinSync"),
        (PERSIST_TAG_TASK_SYSTEM, "WinSyncSystem"),
        (PERSIST_TAG_SERVICE_NAME, "WinSync"),
        (PERSIST_TAG_SERVICE_DISPLAY, "Windows Sync Service"),
        (PERSIST_TAG_DATA_DIR, "WinSync"),
        (PERSIST_TAG_SCT_NAME, DEFAULT_SCT_NAME),
        (PERSIST_TAG_STUB_DLL_NAME, DEFAULT_STUB_DLL_NAME),
        (PERSIST_TAG_STUB_INI_NAME, DEFAULT_STUB_INI_NAME),
        (PERSIST_TAG_COM_CLSID, "{42aedc87-2188-41fd-b9a3-0c966feabec1}"),
    ])
}

pub(super) fn persist_payload(method: u32, op: u32, command: &str) -> Vec<u8> {
    let spec = default_persist_spec();
    persist_payload_with_spec(method, op, command, &spec)
}

/// 构造 `[PSP1][version=1][tag u8][len u16 LE][utf8]*` 名称 spec。
pub(super) fn persist_spec_bytes(fields: &[(u8, &str)]) -> Vec<u8> {
    let mut spec = b"PSP1".to_vec();
    spec.push(1);
    for (tag, value) in fields {
        let len = u16::try_from(value.len()).expect("test value fits u16");
        spec.push(*tag);
        spec.extend_from_slice(&len.to_le_bytes());
        spec.extend_from_slice(value.as_bytes());
    }
    spec
}

/// 与 `persist_payload` 相同，但在 command 之后追加名称 spec；COM 安装再把 DLL 放到最后。
pub(super) fn persist_payload_with_spec(
    method: u32,
    op: u32,
    command: &str,
    spec: &[u8],
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&method.to_le_bytes());
    payload.extend_from_slice(&op.to_le_bytes());
    if op == u32::from(PhantomPersistOp::Install) {
        payload.extend_from_slice(&(command.len() as u32).to_le_bytes());
        payload.extend_from_slice(command.as_bytes());
    }
    payload.extend_from_slice(&(spec.len() as u32).to_le_bytes());
    payload.extend_from_slice(spec);
    if method == 7 && op == u32::from(PhantomPersistOp::Install) {
        payload.extend_from_slice(&(TEST_COM_STUB_DLL.len() as u32).to_le_bytes());
        payload.extend_from_slice(TEST_COM_STUB_DLL);
    }
    payload
}

pub(super) fn decode_command_output_text(payload: &[u8]) -> String {
    let len = u32::from_le_bytes(payload[0..4].try_into().expect("u32 length")) as usize;
    String::from_utf8(payload[4..4 + len].to_vec()).expect("utf8 payload")
}

pub(super) fn decode_error_text(payload: &[u8]) -> String {
    let callback_type = u32::from_le_bytes(payload[0..4].try_into().expect("callback type"));
    assert_eq!(callback_type, u32::from(DemonCallback::ErrorMessage));
    let len = u32::from_le_bytes(payload[4..8].try_into().expect("u32 length")) as usize;
    String::from_utf8(payload[8..8 + len].to_vec()).expect("utf8 payload")
}

/// 断言结果是面向操作员的错误回包，并校验错误文案包含指定片段。
///
/// 失败分支若返回 `DispatchResult::Ignore`，操作员只能等到任务超时；
/// 因此所有可解析失败的分支都应回 `BeaconOutput` + `ErrorMessage`。
/// 把 BOF 分片回包拍平成一条 `Response`，供老测试继续按原生回执断言。
///
/// 分片线格式见 `core/src/dispatch/bof_chunks.rs::parse_chunk`：
/// `[callback_type u32 LE = 0x53][kind u32][seq u32][total u32][len u32][data]`，
/// 帧头固定 20 字节。BOF 回包的 `kind` 必须等于外层命令号（core 侧按命令选
/// 解析器，挂错号会静默丢弃），这里顺手断言，省掉每条用例重复写。
///
/// 单分片与多分片都接：按 `seq` 顺序剥帧头拼接正文，语义等同 core 侧重组。
pub(super) fn flatten_chunks(result: DispatchResult) -> Response {
    /// core 侧分片回调的识别字（小端 u32）。
    const SL_CALLBACK_CHUNK: u32 = 0x53;
    /// 分片帧头字节数：callback_type / kind / seq / total / len 各 u32。
    const CHUNK_HEADER_BYTES: usize = 20;

    match result {
        DispatchResult::Respond(resp) => resp,
        DispatchResult::MultiRespond(chunks) if !chunks.is_empty() => {
            let command_id = chunks[0].command_id;
            let request_id = chunks[0].request_id;
            let mut payload = Vec::new();
            let mut expect_seq = 0u32;
            let mut declared_total = 0u32;
            for chunk in chunks {
                assert_eq!(
                    chunk.command_id, command_id,
                    "同一次 BOF 调用的分片必须挂在同一命令号下"
                );
                assert!(
                    chunk.payload.len() >= CHUNK_HEADER_BYTES,
                    "分片短于 {CHUNK_HEADER_BYTES} 字节，缺帧头"
                );
                let callback_type =
                    u32::from_le_bytes(chunk.payload[0..4].try_into().expect("callback type u32"));
                assert_eq!(callback_type, SL_CALLBACK_CHUNK, "分片必须以 0x53 回调类型开头");
                let kind =
                    u32::from_le_bytes(chunk.payload[4..8].try_into().expect("chunk kind u32"));
                assert_eq!(kind, command_id, "分片 kind 必须等于外层命令号");
                let seq =
                    u32::from_le_bytes(chunk.payload[8..12].try_into().expect("chunk seq u32"));
                assert_eq!(seq, expect_seq, "分片 seq 必须从 0 起连续递增");
                expect_seq += 1;
                let total =
                    u32::from_le_bytes(chunk.payload[12..16].try_into().expect("chunk total u32"));
                assert!(total >= 1, "分片 total 至少为 1");
                if declared_total == 0 {
                    declared_total = total;
                }
                assert_eq!(total, declared_total, "同批分片的 total 必须一致");
                let len =
                    u32::from_le_bytes(chunk.payload[16..20].try_into().expect("chunk len u32"))
                        as usize;
                let end = CHUNK_HEADER_BYTES + len;
                assert!(end <= chunk.payload.len(), "分片声明长度超过实际载荷");
                payload.extend_from_slice(&chunk.payload[CHUNK_HEADER_BYTES..end]);
            }
            assert_eq!(expect_seq, declared_total, "分片数量必须等于声明的 total");
            Response { command_id, request_id, payload }
        }
        other => panic!("expected a single flattened response, got {other:?}"),
    }
}

pub(super) fn assert_error_response(result: DispatchResult, needle: &str) {
    let DispatchResult::Respond(resp) = result else {
        panic!("expected error response, got {result:?}");
    };
    assert_eq!(
        resp.command_id,
        u32::from(DemonCommand::BeaconOutput),
        "error response must use BeaconOutput command id"
    );
    let text = decode_error_text(&resp.payload);
    assert!(text.contains(needle), "unexpected error text: {text}");
}
pub(super) fn harvest_expected_payload(entries: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (kind, path, data) in entries {
        buf.extend_from_slice(&(kind.len() as u32).to_le_bytes());
        buf.extend_from_slice(kind.as_bytes());
        buf.extend_from_slice(&(path.len() as u32).to_le_bytes());
        buf.extend_from_slice(path.as_bytes());
        buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
        buf.extend_from_slice(data);
    }
    buf
}

pub(super) fn make_test_persist_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{prefix}_{}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).expect("create temp persist dir");
    dir
}

// ── parse_u32_le ─────────────────────────────────────────────────────────

#[test]
fn parse_u32_le_reads_correct_value() {
    let buf = [0x01, 0x00, 0x00, 0x00]; // 1 in LE
    let mut offset = 0;
    assert_eq!(parse_u32_le(&buf, &mut offset).expect("parse"), 1);
    assert_eq!(offset, 4);
}

#[test]
fn parse_u32_le_advances_offset() {
    let buf = [0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00];
    let mut offset = 0;
    assert_eq!(parse_u32_le(&buf, &mut offset).expect("first"), 1);
    assert_eq!(parse_u32_le(&buf, &mut offset).expect("second"), 2);
}

#[test]
fn parse_u32_le_short_buffer_returns_err() {
    let buf = [0x01, 0x00, 0x00]; // only 3 bytes
    let mut offset = 0;
    assert!(parse_u32_le(&buf, &mut offset).is_err());
}

// ── parse_bytes_le ───────────────────────────────────────────────────────

#[test]
fn parse_bytes_le_reads_length_prefixed_slice() {
    let data: &[u8] = &[0xAA, 0xBB];
    let mut buf = (data.len() as u32).to_le_bytes().to_vec();
    buf.extend_from_slice(data);
    let mut offset = 0;
    let result = parse_bytes_le(&buf, &mut offset).expect("parse");
    assert_eq!(result, data);
    assert_eq!(offset, 6);
}

#[test]
fn parse_bytes_le_empty_payload_is_ok() {
    let buf = 0u32.to_le_bytes();
    let mut offset = 0;
    let result = parse_bytes_le(&buf, &mut offset).expect("parse");
    assert!(result.is_empty());
}

// ── decode_utf16le_null ──────────────────────────────────────────────────

#[test]
fn decode_utf16le_null_strips_null_terminator() {
    // "Hi\0" encoded as UTF-16LE
    let encoded: Vec<u8> = "Hi\0".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    assert_eq!(decode_utf16le_null(&encoded), "Hi");
}

#[test]
fn decode_utf16le_null_handles_empty_slice() {
    assert_eq!(decode_utf16le_null(&[]), "");
}

// ── write_utf16le_be ─────────────────────────────────────────────────────

#[test]
fn write_utf16le_be_roundtrips_ascii_string() {
    let s = "hello";
    let mut buf = Vec::new();
    write_utf16le_be(&mut buf, s);

    // First 4 bytes: BE length of UTF-16LE bytes (including null terminator)
    // "hello\0" → 6 UTF-16 code units × 2 bytes = 12 bytes
    let len = u32::from_be_bytes(buf[0..4].try_into().expect("len"));
    assert_eq!(len, 12); // 5 chars + NUL = 6 × 2

    let decoded = decode_utf16le_null(&buf[4..]);
    assert_eq!(decoded, s);
}

// ── write_utf16le ────────────────────────────────────────────────────────

#[test]
fn write_utf16le_roundtrips_ascii_string() {
    let s = "hello";
    let mut buf = Vec::new();
    write_utf16le(&mut buf, s);

    // First 4 bytes: LE length of UTF-16LE bytes (including null terminator)
    // "hello\0" → 6 UTF-16 code units × 2 bytes = 12 bytes
    let len = u32::from_le_bytes(buf[0..4].try_into().expect("len"));
    assert_eq!(len, 12); // 5 chars + NUL = 6 × 2

    let decoded = decode_utf16le_null(&buf[4..]);
    assert_eq!(decoded, s);
}

// ── Dispatch routing completeness ────────────────────────────────────────

#[test]
fn dispatch_routes_command_output_returns_ignore() {
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(DemonCommand::CommandOutput, 1, vec![0xAA]);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Ignore), "CommandOutput from server must be ignored");
}

#[test]
fn dispatch_routes_beacon_output_returns_ignore() {
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(DemonCommand::BeaconOutput, 1, vec![0xBB]);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Ignore), "BeaconOutput from server must be ignored");
}

#[test]
fn dispatch_routes_command_get_job_returns_ignore() {
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(DemonCommand::CommandGetJob, 1, vec![]);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    assert!(matches!(result, DispatchResult::Ignore), "CommandGetJob from server must be ignored");
}

// ── unimplemented command error response ─────────────────────────────────

#[test]
fn dispatch_unhandled_command_returns_beacon_output_error_message() {
    // DemonInfo is a server-side-only identifier — it falls into the `_` arm.
    let mut config = SpecterConfig::default();
    let package = DemonPackage::new(DemonCommand::DemonInfo, 42, vec![]);
    let result = dispatch(
        &package,
        &mut config,
        &mut TokenVault::new(),
        &mut DownloadTracker::new(),
        &mut HashMap::new(),
        &mut JobStore::new(),
        &mut Vec::new(),
        &crate::coffeeldr::new_bof_output_queue(),
    );
    let DispatchResult::Respond(resp) = result else {
        panic!("expected Respond, got something else — operator task would hang forever");
    };
    assert_eq!(
        resp.command_id,
        u32::from(DemonCommand::BeaconOutput),
        "unimplemented command response must use BeaconOutput"
    );
    // First u32 LE in payload must be DemonCallback::ErrorMessage (0x0d).
    let callback_type =
        u32::from_le_bytes(resp.payload[0..4].try_into().expect("callback type u32"));
    assert_eq!(
        callback_type,
        u32::from(DemonCallback::ErrorMessage),
        "callback type must be ErrorMessage (0x0d)"
    );
    // The text payload must mention the command name.
    let text_len =
        u32::from_le_bytes(resp.payload[4..8].try_into().expect("text len u32")) as usize;
    let text = std::str::from_utf8(&resp.payload[8..8 + text_len]).expect("utf8 text");
    assert!(
        text.contains("unsupported command"),
        "error text must mention 'unsupported command', got: {text:?}"
    );
    assert!(text.contains("DemonInfo"), "error text must include the command name, got: {text:?}");
}
