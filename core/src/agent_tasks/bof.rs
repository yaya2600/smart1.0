//! 20（`CommandInlineExecute`）编码：把 BOF 本体与可选参数块先展开成
//! `CommandMemFile`（2560）分块，最后追加一条 `CommandInlineExecute`。
//!
//! 线上格式（小端，权威实现见 `agent/specter/src/dispatch/assembly.rs` 与
//! Demon `src/core/Command.c` 的 `CommandInlineExecute`）：
//! `[函数名 u32 长度 + UTF-8 字节][bof_file_id u32][params_file_id u32][flags u32]`
//!
//! 入参约定：字段全部放在 `AgentTaskInfo.extra`，字段名见 `BOF_*_FIELD` 常量。
//! `CommandID = "20"`，`TaskID` 按十六进制写入 `request_id`（`build_jobs` 已完成）。

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD};
use red_cell_common::demon::DemonCommand;
use red_cell_common::operator::AgentTaskInfo;
use serde_json::Value;
use tracing::debug;

use super::AgentCommandError;
use super::command_enc::{random_u32, write_len_prefixed_bytes, write_u32};
use super::upload::build_memfile_chunk_job;
use crate::{Job, UPLOAD_MEMFILE_CHUNK_BYTES};

/// BOF 本体字段：COFF 目标文件的 base64（STANDARD）。必填。
const BOF_FILE_FIELD: &str = "BofFileBase64";
/// 导出函数名字段。缺省为 [`DEFAULT_BOF_FUNCTION`]。
const BOF_FUNCTION_FIELD: &str = "BofFunctionName";
/// 参数块字段：BOF 入参字节的 base64（STANDARD）。空串等同未提供。
const BOF_PARAMS_FIELD: &str = "BofParamsBase64";
/// 线程模式字段：0 同步 / 1 独立线程 / 2 跟随 agent 配置。缺省 2。
const BOF_FLAGS_FIELD: &str = "BofFlags";

/// 缺省导出函数名。Specter 与 Demon 的约定入口都叫 `go`。
const DEFAULT_BOF_FUNCTION: &str = "go";

/// `BofFlags` 缺省值：2，表示让 agent 用自己的 `coffee_threaded` 配置。
const BOF_FLAGS_AGENT_DEFAULT: u32 = 2;

/// BOF 本体与参数块各自的字节上限：8 MiB。
///
/// Specter 侧的 memfile 超过 8 MiB 会落临时文件，而 `into_data()` 要求整块
/// 在内存里，超限时只会拿到空数据。所以 core 在入口直接拒绝，把错误留在
/// 操作台，而不是让 agent 静默执行一个空 BOF。
const BOF_MAX_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// 导出函数名的字节上限：128。
///
/// 正常 BOF 导出名都是 `go` 这类短标识符；上限只用于挡住误把整段脚本塞进
/// 函数名字段的情况。
const BOF_FUNCTION_NAME_MAX_BYTES: usize = 128;

/// 把 20（`CommandInlineExecute`）任务展开为「MemFile 分块 + 执行」序列。
///
/// 顺序固定：先 BOF 本体分块，再可选参数块分块，最后一条执行 job。agent 收到
/// 执行 job 时要求对应 memfile 已完整，因此分块必须全部排在前面的 job 里。
pub fn build_bof_jobs(
    info: &AgentTaskInfo,
    request_id: u32,
    created_at: &str,
    operator: &str,
) -> Result<Vec<Job>, AgentCommandError> {
    let bof = required_bytes(info, BOF_FILE_FIELD)?;
    if bof.is_empty() {
        return Err(invalid("`BofFileBase64` decodes to an empty BOF object"));
    }
    if bof.len() > BOF_MAX_PAYLOAD_BYTES {
        return Err(invalid(format!(
            "`{BOF_FILE_FIELD}` is {} bytes, limit {BOF_MAX_PAYLOAD_BYTES}",
            bof.len()
        )));
    }

    let params = optional_bytes(info, BOF_PARAMS_FIELD)?;
    if let Some(params) = &params
        && params.len() > BOF_MAX_PAYLOAD_BYTES
    {
        return Err(invalid(format!(
            "`{BOF_PARAMS_FIELD}` is {} bytes, limit {BOF_MAX_PAYLOAD_BYTES}",
            params.len()
        )));
    }
    // 空参数块按「无参数」处理：agent 用随机 id 查不到条目时就当空参数，
    // 额外下发一个 0 字节 memfile 只会白占一个 id。
    let params = params.filter(|bytes| !bytes.is_empty());

    let function = function_name(info)?;
    let flags = parse_flags(info)?;

    let bof_memfile_id = random_u32();
    let mut jobs = Vec::new();
    push_memfile_chunks(&mut jobs, bof_memfile_id, &bof, info, created_at, operator)?;

    let params_memfile_id = match &params {
        Some(bytes) => {
            let id = random_u32();
            push_memfile_chunks(&mut jobs, id, bytes, info, created_at, operator)?;
            id
        }
        // 无参数时仍要给一个 id：agent 查不到条目就按「无参数」执行，
        // 协议字段不能省。
        None => random_u32(),
    };

    let mut payload = Vec::with_capacity(function.len() + 16);
    write_len_prefixed_bytes(&mut payload, function.as_bytes())?;
    write_u32(&mut payload, bof_memfile_id);
    write_u32(&mut payload, params_memfile_id);
    write_u32(&mut payload, flags);

    debug!(
        bof_bytes = bof.len(),
        params_bytes = params.as_ref().map_or(0, Vec::len),
        function = %function,
        flags,
        jobs = jobs.len() + 1,
        "dispatching 20 InlineExecute"
    );

    jobs.push(Job {
        command: u32::from(DemonCommand::CommandInlineExecute),
        request_id,
        payload,
        command_line: info.command_line.clone(),
        task_id: info.task_id.clone(),
        created_at: created_at.to_owned(),
        operator: operator.to_owned(),
    });

    Ok(jobs)
}

/// 按 `UPLOAD_MEMFILE_CHUNK_BYTES`（当前 8 MiB）分块追加 `CommandMemFile` job，
/// 保持 `total_size` 是整块长度。
fn push_memfile_chunks(
    jobs: &mut Vec<Job>,
    memfile_id: u32,
    bytes: &[u8],
    info: &AgentTaskInfo,
    created_at: &str,
    operator: &str,
) -> Result<(), AgentCommandError> {
    let total_size = bytes.len() as u64;
    for chunk in bytes.chunks(UPLOAD_MEMFILE_CHUNK_BYTES) {
        jobs.push(build_memfile_chunk_job(
            memfile_id,
            total_size,
            chunk,
            &info.task_id,
            created_at,
            operator,
            &info.command_line,
        )?);
    }
    Ok(())
}

/// 读取必填的 base64 字节字段。
fn required_bytes(info: &AgentTaskInfo, field: &'static str) -> Result<Vec<u8>, AgentCommandError> {
    let value = info.extra.get(field).ok_or(AgentCommandError::MissingField { field })?;
    let Value::String(encoded) = value else {
        return Err(invalid(format!("`{field}` must be a base64 string")));
    };
    decode_base64(field, encoded)
}

/// 读取可选的 base64 字节字段；字段不存在时返回 `None`。
fn optional_bytes(
    info: &AgentTaskInfo,
    field: &'static str,
) -> Result<Option<Vec<u8>>, AgentCommandError> {
    let Some(value) = info.extra.get(field) else {
        return Ok(None);
    };
    let Value::String(encoded) = value else {
        return Err(invalid(format!("`{field}` must be a base64 string")));
    };
    decode_base64(field, encoded).map(Some)
}

/// base64 解码：先按标准带填充解，失败再容忍去掉填充的变体。
fn decode_base64(field: &'static str, encoded: &str) -> Result<Vec<u8>, AgentCommandError> {
    let trimmed = encoded.trim();
    BASE64_STANDARD.decode(trimmed).or_else(|strict_error| {
        STANDARD_NO_PAD.decode(trimmed).map_err(|_| AgentCommandError::InvalidBase64Field {
            field: field.to_owned(),
            message: strict_error.to_string(),
        })
    })
}

/// 解析导出函数名，缺省 `go`。
fn function_name(info: &AgentTaskInfo) -> Result<String, AgentCommandError> {
    let Some(value) = info.extra.get(BOF_FUNCTION_FIELD) else {
        return Ok(DEFAULT_BOF_FUNCTION.to_owned());
    };
    let Value::String(text) = value else {
        return Err(invalid(format!("`{BOF_FUNCTION_FIELD}` must be a string")));
    };
    let name = text.trim();
    if name.is_empty() {
        return Err(invalid(format!("`{BOF_FUNCTION_FIELD}` must not be empty")));
    }
    if name.len() > BOF_FUNCTION_NAME_MAX_BYTES {
        return Err(invalid(format!(
            "`{BOF_FUNCTION_FIELD}` is {} bytes, limit {BOF_FUNCTION_NAME_MAX_BYTES}",
            name.len()
        )));
    }
    Ok(name.to_owned())
}

/// 解析线程模式。非法值必须报错，不能像通用可选数值字段那样静默降级。
fn parse_flags(info: &AgentTaskInfo) -> Result<u32, AgentCommandError> {
    let Some(value) = info.extra.get(BOF_FLAGS_FIELD) else {
        return Ok(BOF_FLAGS_AGENT_DEFAULT);
    };
    let flags = match value {
        Value::String(text) => text
            .trim()
            .parse::<u32>()
            .map_err(|_| invalid(format!("`{BOF_FLAGS_FIELD}` must be 0, 1 or 2, got `{text}`")))?,
        Value::Number(number) => number
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| invalid(format!("`{BOF_FLAGS_FIELD}` must be 0, 1 or 2")))?,
        _ => return Err(invalid(format!("`{BOF_FLAGS_FIELD}` must be 0, 1 or 2"))),
    };
    match flags {
        // 0 = 同步执行；1 = 独立线程；2 = 跟随 agent 的 coffee_threaded 配置。
        0..=2 => Ok(flags),
        _ => Err(invalid(format!("`{BOF_FLAGS_FIELD}` must be 0, 1 or 2, got {flags}"))),
    }
}

/// 构造统一的 BOF 请求错误。
fn invalid(message: impl Into<String>) -> AgentCommandError {
    AgentCommandError::InvalidBofRequest { message: message.into() }
}

#[cfg(test)]
mod bof_tests;
