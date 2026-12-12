//! Task-encoding helpers: build agent jobs and encode Demon binary payloads.

mod helpers;
mod payload;

#[cfg(test)]
mod clipboard_tests;

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use helpers::{parse_bool_field, parse_u32_field};
use payload::{
    encode_fs_payload, encode_inject_dll_payload, encode_inject_shellcode_payload,
    encode_kerberos_payload, encode_proc_command_payload, encode_proc_list_payload,
    encode_socket_payload, encode_spawn_dll_payload, encode_token_payload,
};
// Re-export binary helpers consumed by sibling modules (upload, websocket mod).
pub use helpers::{encode_utf16, random_u32, write_len_prefixed_bytes, write_u32, write_u64};
// Re-export subcommand parsers used by sibling modules (dispatch/agents).
pub use payload::{filesystem_subcommand, socket_command};
use red_cell_common::clipboard;
use red_cell_common::demon::{DemonCommand, DemonFilesystemCommand};
use red_cell_common::input;
use red_cell_common::operator::FlatInfo;
use serde_json::Value;
use time::OffsetDateTime;
use tracing::debug;

use super::AgentCommandError;
use crate::Job;

// ── 2600 输入批次 ───────────────────────────────────────────────────────────

/// 2600 输入批次的专用 base64 字段名。
///
/// 前端先把 `common::input::encode(&InputBatch)` 的二进制结果整体做 base64，
/// 再放进这个字段；core 解码后必须重新走一遍 `decode` 校验才允许下发。
const INPUT_BATCH_FIELD: &str = "InputBatchBase64";

/// 通用原始载荷字段名的兼容别名。
///
/// 早期调用方（含 AI 工具直调 `agent.task`）习惯用 `PayloadBase64`，
/// 这里保留同名入口，但 2600 仍只接受 base64，不接受 `Payload` 文本字段：
/// 输入批次是二进制，按 UTF-8 字符串传会把事件标签改坏。
const INPUT_BATCH_FIELD_ALIAS: &str = "PayloadBase64";

// ── 2610 剪切板请求 ────────────────────────────────────────────────────────

/// 2610 剪切板请求的专用 base64 字段名。
///
/// 前端把 `common::clipboard::encode_request(&ClipboardRequest)` 的字节整体
/// 做 base64 后放进这个字段；core 解码后用 `decode_request` 复核一遍再下发。
const CLIPBOARD_REQUEST_FIELD: &str = "ClipboardBase64";

/// 通用原始载荷字段名，作为 2610 请求的兼容别名（与 2600 的约定一致）。
const CLIPBOARD_REQUEST_FIELD_ALIAS: &str = "PayloadBase64";

// ── Job builders ────────────────────────────────────────────────────────────

#[cfg(test)]
pub fn build_job(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Job, AgentCommandError> {
    let mut jobs = build_jobs(info, "")?;
    jobs.pop().ok_or(AgentCommandError::MissingField { field: "CommandID" })
}

pub fn build_jobs(
    info: &red_cell_common::operator::AgentTaskInfo,
    operator: &str,
) -> Result<Vec<Job>, AgentCommandError> {
    let command_id = info.command_id.trim();
    let task_id_trimmed = info.task_id.trim();
    let request_id = u32::from_str_radix(task_id_trimmed, 16)
        .map_err(|_| AgentCommandError::InvalidTaskId { task_id: info.task_id.clone() })?;

    if is_teamserver_note_command(info) {
        return Err(AgentCommandError::MissingNote);
    }

    let command = if is_exit_command(info) {
        u32::from(DemonCommand::CommandExit)
    } else {
        command_id.parse::<u32>().map_err(|_| AgentCommandError::InvalidCommandId {
            command_id: command_id.to_owned(),
        })?
    };
    let created_at = OffsetDateTime::now_utc().unix_timestamp().to_string();

    if command == u32::from(DemonCommand::CommandFs)
        && matches!(filesystem_subcommand(info)?, DemonFilesystemCommand::Upload)
    {
        return build_upload_jobs(info, request_id, &created_at, operator);
    }

    // 20 号 InlineExecute 必须先发 memfile 再发执行 job，只能在这里提前返回。
    if command == u32::from(DemonCommand::CommandInlineExecute) {
        return super::bof::build_bof_jobs(info, request_id, &created_at, operator);
    }

    let payload = task_payload(info, command)?;
    Ok(vec![Job {
        command,
        request_id,
        payload,
        command_line: info.command_line.clone(),
        task_id: info.task_id.clone(),
        created_at,
        operator: operator.to_owned(),
    }])
}

fn task_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
    command: u32,
) -> Result<Vec<u8>, AgentCommandError> {
    if is_exit_command(info) {
        return Ok(exit_method(info).to_be_bytes().to_vec());
    }

    // 2600 输入批次必须先过协议校验再下发；不能交给通用原始载荷旁路，
    // 否则坏批次会原样送到 agent，只在注入侧失败，日志里也定位不到。
    if command == u32::from(DemonCommand::CommandInput) {
        return encode_input_payload(info);
    }

    // 2610 剪切板请求同样先过协议校验：未知 op、Get 携带文本、长度越界
    // 都必须在 core 侧拦下，不能交给下面的原始载荷旁路原样下发。
    if command == u32::from(DemonCommand::CommandClipboard) {
        return encode_clipboard_payload(info);
    }

    if let Some(payload) = raw_task_payload(info)? {
        return Ok(payload);
    }

    if command == u32::from(DemonCommand::CommandProcList) {
        return Ok(encode_proc_list_payload(info));
    }

    if command == u32::from(DemonCommand::CommandFs) {
        return encode_fs_payload(info);
    }

    if command == u32::from(DemonCommand::CommandProc) {
        return encode_proc_command_payload(info);
    }

    if command == u32::from(DemonCommand::CommandInjectShellcode) {
        return encode_inject_shellcode_payload(info);
    }

    if command == u32::from(DemonCommand::CommandToken) {
        return encode_token_payload(info);
    }

    if command == u32::from(DemonCommand::CommandSocket) {
        return encode_socket_payload(info);
    }

    if command == u32::from(DemonCommand::CommandKerberos) {
        return encode_kerberos_payload(info);
    }

    if command == u32::from(DemonCommand::CommandInjectDll) {
        return encode_inject_dll_payload(info);
    }

    if command == u32::from(DemonCommand::CommandSpawnDll) {
        return encode_spawn_dll_payload(info);
    }

    // Allow known Demon commands to proceed with an empty payload (they may
    // legitimately require none), but reject unrecognised numeric command IDs
    // that also lack an explicit raw payload — those are protocol validation
    // errors that should not be silently enqueued.
    if DemonCommand::try_from(command).is_err() {
        return Err(AgentCommandError::UnsupportedCommandId { command_id: command });
    }

    Ok(Vec::new())
}

pub use super::upload::build_upload_jobs;

// ── Note / exit helpers ─────────────────────────────────────────────────────

pub fn note_from_task(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Option<String>, AgentCommandError> {
    if !is_teamserver_note_command(info) {
        return Ok(None);
    }

    let note = info
        .arguments
        .clone()
        .or_else(|| info.task_message.clone())
        .or_else(|| flat_info_string_from_extra(&info.extra, &["Note", "note"]))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or(AgentCommandError::MissingNote)?;

    if note.len() > red_cell_common::operator::MAX_AGENT_NOTE_LEN {
        return Err(AgentCommandError::NoteTooLong {
            length: note.len(),
            limit: red_cell_common::operator::MAX_AGENT_NOTE_LEN,
        });
    }

    Ok(Some(note))
}

pub fn is_teamserver_note_command(info: &red_cell_common::operator::AgentTaskInfo) -> bool {
    info.command_id.eq_ignore_ascii_case("Teamserver")
        && info.command.as_deref().is_some_and(|command| {
            command.eq_ignore_ascii_case("note") || command.eq_ignore_ascii_case("agent::note")
        })
}

pub fn is_exit_command(info: &red_cell_common::operator::AgentTaskInfo) -> bool {
    let command_id = info.command_id.trim();
    if command_id == u32::from(DemonCommand::CommandExit).to_string() {
        return true;
    }
    // 只有未显式指定数字命令号（或 Teamserver 控制命令）时，才把 `Command=kill` 视为停机别名；
    // 否则在交互终端里执行 `kill`（CommandID=4112）会被误判成终止 Agent。
    let allows_alias = command_id.is_empty() || command_id.eq_ignore_ascii_case("Teamserver");
    allows_alias
        && info.command.as_deref().is_some_and(|command| {
            command.eq_ignore_ascii_case("kill") || command.eq_ignore_ascii_case("agent::kill")
        })
}

fn exit_method(info: &red_cell_common::operator::AgentTaskInfo) -> u32 {
    match info.arguments.as_deref() {
        Some(argument) if argument.eq_ignore_ascii_case("process") => 2,
        _ => 1,
    }
}

// ── Agent ID parsing ────────────────────────────────────────────────────────

pub fn parse_agent_id(agent_id: &str) -> Result<u32, AgentCommandError> {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        return Err(AgentCommandError::MissingAgentId);
    }

    u32::from_str_radix(trimmed.trim_start_matches("0x").trim_start_matches("0X"), 16)
        .map_err(|_| AgentCommandError::InvalidAgentId { agent_id: trimmed.to_owned() })
}

// ── Field extraction helpers ────────────────────────────────────────────────

pub fn flat_info_string(info: &FlatInfo, keys: &[&str]) -> Option<String> {
    flat_info_string_from_extra(&info.fields, keys)
}

pub fn flat_info_string_from_extra(
    extra: &BTreeMap<String, Value>,
    keys: &[&str],
) -> Option<String> {
    keys.iter().find_map(|key| extra.get(*key)).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn raw_task_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Option<Vec<u8>>, AgentCommandError> {
    if let Some(payload) = flat_info_string_from_extra(&info.extra, &["PayloadBase64"]) {
        let decoded = BASE64_STANDARD.decode(payload.trim()).map_err(|error| {
            AgentCommandError::InvalidBase64Field {
                field: "PayloadBase64".to_owned(),
                message: error.to_string(),
            }
        })?;
        return Ok(Some(decoded));
    }

    Ok(flat_info_string_from_extra(&info.extra, &["Payload"]).map(|payload| payload.into_bytes()))
}

/// 编码 2600（`CommandInput`）载荷。
///
/// 输入批次是二进制结构，不能用 `Payload` 文本字段承载。这里只认两个
/// base64 字段（专用名 + 兼容别名），解码后再用 `common::input::decode`
/// 做一次严格校验：标签未知、事件数超限、坐标/文本越界都会在 core 侧被拒，
/// 不会把坏批次发给 agent。
///
/// 校验与下发共用同一份字节，不做二次编码，避免无意义的内存拷贝。
fn encode_input_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let (field, encoded) = [INPUT_BATCH_FIELD, INPUT_BATCH_FIELD_ALIAS]
        .into_iter()
        .find_map(|field| {
            flat_info_string_from_extra(&info.extra, &[field]).map(|value| (field, value))
        })
        .ok_or(AgentCommandError::MissingField { field: INPUT_BATCH_FIELD })?;

    let payload = decode_base64_field(field, &encoded)?;
    let batch = input::decode(&payload)
        .map_err(|error| AgentCommandError::InvalidInputBatch { message: error.to_string() })?;

    // 高频路径：每批一条 debug；INFO 会话日志由 Tauri 命令侧在启用控制时记录。
    debug!(
        seq = batch.seq,
        events = batch.events.len(),
        bytes = payload.len(),
        "dispatching 2600 input batch"
    );

    Ok(payload)
}

/// 编码 2610（`CommandClipboard`）载荷。
///
/// 与 2600 相同：只认 base64 字段（专用名 + 兼容别名），解码后用
/// `common::clipboard::decode_request` 做一次严格校验，校验通过就原样下发
/// 同一份字节，不做二次编码。
///
/// 这一步把「协议错误」留在 core：未知 op、`Get` 带文本、声明长度与实际
/// 字节数不符都会映射成 [`AgentCommandError::InvalidClipboardRequest`]，
/// 前端能立刻看到原因，而不是等 agent 返回一个笼统的失败。
fn encode_clipboard_payload(
    info: &red_cell_common::operator::AgentTaskInfo,
) -> Result<Vec<u8>, AgentCommandError> {
    let (field, encoded) = [CLIPBOARD_REQUEST_FIELD, CLIPBOARD_REQUEST_FIELD_ALIAS]
        .into_iter()
        .find_map(|field| {
            flat_info_string_from_extra(&info.extra, &[field]).map(|value| (field, value))
        })
        .ok_or(AgentCommandError::MissingField { field: CLIPBOARD_REQUEST_FIELD })?;

    let payload = decode_base64_field(field, &encoded)?;
    let request = clipboard::decode_request(&payload).map_err(|error| {
        AgentCommandError::InvalidClipboardRequest { message: error.to_string() }
    })?;

    debug!(
        op = ?request.op,
        text_bytes = request.text.len(),
        bytes = payload.len(),
        "dispatching 2610 clipboard request"
    );

    Ok(payload)
}

pub fn required_string(
    info: &red_cell_common::operator::AgentTaskInfo,
    keys: &[&str],
    field: &'static str,
) -> Result<String, AgentCommandError> {
    string_field(info, keys).ok_or(AgentCommandError::MissingField { field })
}

fn required_u32(
    info: &red_cell_common::operator::AgentTaskInfo,
    keys: &[&str],
    field: &'static str,
) -> Result<u32, AgentCommandError> {
    let value = required_string(info, keys, field)?;
    parse_u32_field(field, &value)
}

fn optional_u32(info: &red_cell_common::operator::AgentTaskInfo, keys: &[&str]) -> Option<u32> {
    string_field(info, keys).and_then(|value| {
        let trimmed = value.trim();
        match trimmed.parse::<u32>() {
            Ok(n) => Some(n),
            Err(err) => {
                debug!(
                    field = ?keys,
                    value = trimmed,
                    %err,
                    "optional_u32: ignoring unparseable value"
                );
                None
            }
        }
    })
}

fn optional_base64(
    info: &red_cell_common::operator::AgentTaskInfo,
    keys: &[&str],
) -> Result<Option<Vec<u8>>, AgentCommandError> {
    string_field(info, keys).map(|value| decode_base64_field(keys[0], &value)).transpose()
}

fn decode_base64_required(
    info: &red_cell_common::operator::AgentTaskInfo,
    keys: &[&str],
    field: &'static str,
) -> Result<Vec<u8>, AgentCommandError> {
    let value = required_string(info, keys, field)?;
    decode_base64_field(field, &value)
}

fn decode_base64_field(field: &str, value: &str) -> Result<Vec<u8>, AgentCommandError> {
    BASE64_STANDARD.decode(value.trim()).map_err(|error| AgentCommandError::InvalidBase64Field {
        field: field.to_owned(),
        message: error.to_string(),
    })
}

fn string_field(info: &red_cell_common::operator::AgentTaskInfo, keys: &[&str]) -> Option<String> {
    for key in keys {
        match *key {
            "Arguments" => {
                if let Some(value) = info.arguments.clone() {
                    return Some(value);
                }
            }
            "SubCommand" => {
                if let Some(value) = info.sub_command.clone() {
                    return Some(value);
                }
            }
            "Command" => {
                if let Some(value) = info.command.clone() {
                    return Some(value);
                }
            }
            _ => {}
        }

        if let Some(value) = info.extra.get(*key) {
            match value {
                Value::String(text) => return Some(text.clone()),
                Value::Bool(flag) => return Some(flag.to_string()),
                Value::Number(number) => return Some(number.to_string()),
                _ => {}
            }
        }
    }

    None
}

fn extra_bool(info: &red_cell_common::operator::AgentTaskInfo, keys: &[&str]) -> Option<bool> {
    for key in keys {
        let Some(value) = info.extra.get(*key) else {
            continue;
        };
        match value {
            Value::Bool(flag) => return Some(*flag),
            Value::String(text) => {
                if let Ok(flag) = parse_bool_field(key, text) {
                    return Some(flag);
                }
            }
            Value::Number(number) => return Some(number.as_u64().unwrap_or_default() != 0),
            _ => {}
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use red_cell_common::input::{InputBatch, InputEvent, encode as encode_input_batch};
    use red_cell_common::operator::{AgentTaskInfo, MAX_AGENT_NOTE_LEN};
    use serde_json::Value;

    fn note_task(note: String) -> AgentTaskInfo {
        AgentTaskInfo {
            command_id: "Teamserver".to_owned(),
            command: Some("agent::note".to_owned()),
            arguments: Some(note),
            ..AgentTaskInfo::default()
        }
    }

    #[test]
    fn note_from_task_accepts_note_at_limit() {
        let note = "x".repeat(MAX_AGENT_NOTE_LEN);
        let info = note_task(note.clone());

        let extracted = note_from_task(&info).expect("note at limit should be accepted");
        assert_eq!(extracted, Some(note));
    }

    #[test]
    fn note_from_task_rejects_oversized_note() {
        let note = "x".repeat(MAX_AGENT_NOTE_LEN + 1);
        let info = note_task(note);

        let err = note_from_task(&info).expect_err("oversized note should be rejected");
        match err {
            AgentCommandError::NoteTooLong { length, limit } => {
                assert_eq!(length, MAX_AGENT_NOTE_LEN + 1);
                assert_eq!(limit, MAX_AGENT_NOTE_LEN);
            }
            other => panic!("expected NoteTooLong, got {other:?}"),
        }
    }

    #[test]
    fn note_from_task_rejects_oversized_note_from_task_message() {
        let note = "y".repeat(MAX_AGENT_NOTE_LEN + 1024);
        let info = AgentTaskInfo {
            command_id: "Teamserver".to_owned(),
            command: Some("agent::note".to_owned()),
            task_message: Some(note),
            ..AgentTaskInfo::default()
        };

        let err = note_from_task(&info).expect_err("oversized note_message should be rejected");
        assert!(matches!(err, AgentCommandError::NoteTooLong { .. }));
    }

    #[test]
    fn note_from_task_rejects_missing_note() {
        let info = AgentTaskInfo {
            command_id: "Teamserver".to_owned(),
            command: Some("agent::note".to_owned()),
            ..AgentTaskInfo::default()
        };

        let err = note_from_task(&info).expect_err("empty note should be rejected");
        assert!(matches!(err, AgentCommandError::MissingNote));
    }

    #[test]
    fn note_from_task_returns_none_for_non_note_commands() {
        let info = AgentTaskInfo {
            command_id: "42".to_owned(),
            command: Some("ls".to_owned()),
            arguments: Some("x".repeat(MAX_AGENT_NOTE_LEN + 1024)),
            ..AgentTaskInfo::default()
        };

        let extracted =
            note_from_task(&info).expect("non-note commands should not trigger validation");
        assert_eq!(extracted, None);
    }

    // ── 2600 输入批次 ──────────────────────────────────────────────────────

    /// Windows 虚拟键码：字母 A（0x41）。测试只需要一个合法的非零键码。
    const VK_A: u16 = 0x41;

    /// 构造一条 2600 任务；`extra` 直接对应前端塞入的扁平字段。
    fn input_task(extra: BTreeMap<String, Value>) -> AgentTaskInfo {
        AgentTaskInfo {
            task_id: "1".to_owned(),
            command_id: u32::from(DemonCommand::CommandInput).to_string(),
            extra,
            ..AgentTaskInfo::default()
        }
    }

    /// 把测试批次编码成指定 base64 字段。
    fn input_extra_field(field: &str, batch: &InputBatch) -> BTreeMap<String, Value> {
        let bytes = encode_input_batch(batch).expect("test batch should encode");
        BTreeMap::from([(field.to_owned(), Value::String(BASE64_STANDARD.encode(bytes)))])
    }

    #[test]
    fn input_task_payload_accepts_valid_batch() {
        let batch = InputBatch::new(
            7,
            vec![
                InputEvent::key(VK_A, true).expect("key down should be valid"),
                InputEvent::key(VK_A, false).expect("key up should be valid"),
            ],
        );
        let info = input_task(input_extra_field("InputBatchBase64", &batch));

        let job = build_job(&info).expect("valid input batch should build a job");
        assert_eq!(job.command, u32::from(DemonCommand::CommandInput));
        assert_eq!(
            red_cell_common::input::decode(&job.payload).expect("payload should decode"),
            batch
        );
    }

    #[test]
    fn input_task_payload_accepts_payload_base64_alias() {
        let batch =
            InputBatch::new(8, vec![InputEvent::text("hi").expect("text event should be valid")]);
        let info = input_task(input_extra_field("PayloadBase64", &batch));

        let job = build_job(&info).expect("PayloadBase64 alias should be accepted");
        assert_eq!(
            red_cell_common::input::decode(&job.payload).expect("payload should decode"),
            batch
        );
    }

    #[test]
    fn input_task_payload_rejects_missing_batch() {
        let info = input_task(BTreeMap::new());

        let err = build_job(&info).expect_err("missing batch should be rejected");
        assert!(matches!(err, AgentCommandError::MissingField { field: "InputBatchBase64" }));
    }

    #[test]
    fn input_task_payload_rejects_invalid_base64() {
        let info = input_task(BTreeMap::from([(
            "InputBatchBase64".to_owned(),
            Value::String("not-base64!!".to_owned()),
        )]));

        let err = build_job(&info).expect_err("bad base64 should be rejected");
        assert!(matches!(
            err,
            AgentCommandError::InvalidBase64Field { field, .. } if field == "InputBatchBase64"
        ));
    }

    #[test]
    fn input_task_payload_rejects_malformed_batch() {
        // 3 字节：只有半截批次头，`decode` 必须在长度检查处拒绝。
        let info = input_task(BTreeMap::from([(
            "InputBatchBase64".to_owned(),
            Value::String(BASE64_STANDARD.encode([0u8, 0, 0])),
        )]));

        let err = build_job(&info).expect_err("truncated batch should be rejected");
        assert!(matches!(err, AgentCommandError::InvalidInputBatch { .. }));
    }
}
