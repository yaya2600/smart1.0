//! SFTP 文件工具：目录列表、读、写、建目录、删、重命名。
//!
//! 协议层 `core/src/remote/sftp.rs` 与前端六个 Tauri 命令已经能用，本文件只补
//! 一条 AI 通路：参数归一化与结果裁剪留在这里，真正的 SFTP 动作统一走
//! `CoreCommand::SessionCommand` 落到 `app/src/core/dispatch/remote_sftp.rs`。
//! GUI 命令与 AI 工具共用同一段业务，规则只有一份，没有第二套实现。
//!
//! SFTP 会话随 `remote_ssh_open` 一并登记并打开，`remote_session_close` 完整收尾，
//! 所以这里不另开 open / close 工具；没打开时后续调用自然拿到 `SFTP_NOT_OPEN`。
//!
//! 目标是用户自己的机器，AI 有完全操作权：没有确认弹窗、没有审批、没有接管锁。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::remote::{
    ARG_SESSION_ID, FIELD_SESSION_ID, SOURCE_ADHOC, optional_raw_string, required_session_id,
    with_source,
};
use super::runtime::{CoreCommand, CoreDispatch};

/// 参数名：远端绝对路径。
const ARG_PATH: &str = "path";
/// 参数名：写入内容的明文（便捷入参，工具层转成 base64）。
const ARG_TEXT: &str = "text";
/// 参数名：写入内容的 base64（二进制安全入参）。
const ARG_DATA_BASE64: &str = "dataBase64";
/// 参数名：读 / 写的绝对字节偏移。
const ARG_OFFSET: &str = "offset";
/// 参数名：本次读取的字节上限。
const ARG_LEN: &str = "len";
/// 参数名：`offset==0` 时是否覆盖整文件。
const ARG_TRUNCATE: &str = "truncate";
/// 参数名：删除对象是否为目录（必须与远端类型一致）。
const ARG_IS_DIR: &str = "isDir";
/// 参数名：重命名 / 移动的源路径。
const ARG_FROM: &str = "from";
/// 参数名：重命名 / 移动的目标路径。
const ARG_TO: &str = "to";

/// 会话命令名：列目录。
const COMMAND_LIST: &str = "remote.sftp_list";
/// 会话命令名：按偏移读一段。
const COMMAND_READ: &str = "remote.sftp_read";
/// 会话命令名：按偏移写一段。
const COMMAND_WRITE: &str = "remote.sftp_write";
/// 会话命令名：新建目录。
const COMMAND_MKDIR: &str = "remote.sftp_mkdir";
/// 会话命令名：删除文件或目录。
const COMMAND_REMOVE: &str = "remote.sftp_remove";
/// 会话命令名：重命名 / 移动。
const COMMAND_RENAME: &str = "remote.sftp_rename";

/// 返回字段名：远端绝对路径。
const FIELD_PATH: &str = "path";
/// 返回字段名：本次读 / 写的绝对字节偏移。
const FIELD_OFFSET: &str = "offset";
/// 返回字段名：实际读到的字节数。
const FIELD_BYTES: &str = "bytes";
/// 返回字段名：读到内容的文本预览。
const FIELD_TEXT: &str = "text";
/// 返回字段名：读到内容的 base64（二进制安全）。
const FIELD_DATA_BASE64: &str = "dataBase64";
/// 返回字段名：内容是否被截断（文件还有后续 / 文本预览被裁剪）。
const FIELD_TRUNCATED: &str = "truncated";
/// 返回字段名：删除对象是否为目录。
const FIELD_IS_DIR: &str = "isDir";
/// 返回字段名：重命名源路径。
const FIELD_FROM: &str = "from";
/// 返回字段名：重命名目标路径。
const FIELD_TO: &str = "to";
/// 返回字段名：写入是否覆盖整文件。
const FIELD_TRUNCATE: &str = "truncate";

/// 读取长度下界：0 字节没有意义。
const MIN_LEN: u64 = 1;
/// 协议层单块上限（字节）：读写口径的唯一来源。
const MAX_LEN_U32: u32 = crate::remote::sftp::SFTP_CHUNK_MAX_BYTES;
/// 读取长度缺省值与上界（u64）：直接沿用协议层 256 KiB，避免两处口径漂移。
const MAX_LEN: u64 = MAX_LEN_U32 as u64;
/// 单块上限（usize）：工具层比对 base64 解码后长度时用。
const MAX_LEN_USIZE: usize = MAX_LEN_U32 as usize;
/// 偏移缺省值：从文件开头读 / 写。
const DEFAULT_OFFSET: u64 = 0;

/// 列出远端目录。结果由目录项数组组成，`result_page_bytes` 对目录项不做裁剪
/// （条目名本身很短，裁半截反而让模型拼不回完整路径），保留参数只为与其它
/// 工具共用同一套 `call()` 形状。
pub async fn run_list(
    core: &dyn CoreDispatch,
    args: &Value,
    _result_page_bytes: usize,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let path = Args::new(args).required_str(ARG_PATH)?;

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_LIST.to_owned(),
            params: json!({ ARG_SESSION_ID: session_id, ARG_PATH: path }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_LIST,
        session_id,
        path = %path,
        "列出 SFTP 目录"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[(FIELD_SESSION_ID, json!(session_id)), (FIELD_PATH, json!(path))],
    )))
}

/// 按偏移读一段文件，返回 base64 原始字节 + 文本预览。
///
/// 文本预览按 `result_page_bytes` 截断，避免一个 `cat` 把模型上下文顶爆；
/// `dataBase64` 保留本次读到的完整字节，模型要原样搬运 / 回写时不用再猜编码。
/// `bytes` 是实际读到的字节数，`truncated` 合并了「文件还有后续」与「预览被裁剪」。
pub async fn run_read(
    core: &dyn CoreDispatch,
    args: &Value,
    result_page_bytes: usize,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let path = reader.required_str(ARG_PATH)?;
    let offset = reader.optional_u64(ARG_OFFSET, 0, u64::MAX)?.unwrap_or(DEFAULT_OFFSET);
    let len = reader.optional_u64(ARG_LEN, MIN_LEN, MAX_LEN)?.unwrap_or(MAX_LEN);

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_READ.to_owned(),
            params: json!({
                ARG_SESSION_ID: session_id,
                ARG_PATH: path,
                ARG_OFFSET: offset,
                ARG_LEN: len,
            }),
        })
        .await?;

    let raw_text = data.get(FIELD_TEXT).and_then(|value| value.as_str()).unwrap_or_default();
    let (text, text_cut) = super::workspace::truncate_bytes(raw_text, result_page_bytes);
    let dispatch_cut = data.get(FIELD_TRUNCATED).and_then(|value| value.as_bool()).unwrap_or(false);
    let truncated = text_cut || dispatch_cut;
    let bytes = data.get(FIELD_BYTES).cloned().unwrap_or(json!(0));
    let returned_offset = data.get(FIELD_OFFSET).cloned().unwrap_or(json!(offset));
    let data_base64 = data.get(FIELD_DATA_BASE64).cloned().unwrap_or(Value::Null);
    // 取值放在宏外：tracing 宏展开会引入同名的 `field::Value` trait，宏内写 `Value::as_u64` 会被解析成 trait。
    let result_bytes = data.get(FIELD_BYTES).and_then(|value| value.as_u64()).unwrap_or(0);

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_READ,
        session_id,
        bytes = result_bytes,
        truncated,
        "读取 SFTP 文件片段"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[
            (FIELD_SESSION_ID, json!(session_id)),
            (FIELD_PATH, json!(path)),
            (FIELD_OFFSET, returned_offset),
            (FIELD_BYTES, bytes),
            (FIELD_DATA_BASE64, data_base64),
            (FIELD_TEXT, json!(text)),
            (FIELD_TRUNCATED, json!(truncated)),
        ],
    )))
}

/// 按偏移写一段。`text` 与 `dataBase64` 二选一：前者在工具层转成 base64，
/// 后者保持二进制安全；两者同时给出或都不给都直接报错，不猜模型意图。
///
/// base64 合法性与 ≤256 KiB 在工具层先挡一次，派发层再权威解码一次；
/// 超限不静默截断，避免悄悄丢数据。`offset==0 && truncate==true` 覆盖整文件。
pub async fn run_write(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let path = reader.required_str(ARG_PATH)?;
    let offset = reader.optional_u64(ARG_OFFSET, 0, u64::MAX)?.unwrap_or(DEFAULT_OFFSET);
    let truncate = reader.optional_bool(ARG_TRUNCATE)?.unwrap_or(false);

    let text = optional_raw_string(args, ARG_TEXT)?;
    let raw_base64 = optional_raw_string(args, ARG_DATA_BASE64)?;
    let data_base64 = match (text, raw_base64) {
        (Some(_), Some(_)) => {
            return Err(ToolError::invalid(format!(
                "`{ARG_TEXT}` 与 `{ARG_DATA_BASE64}` 不能同时给出，请二选一"
            )));
        }
        (Some(plain), None) => BASE64.encode(plain.as_bytes()),
        (None, Some(encoded)) => encoded,
        (None, None) => {
            return Err(ToolError::invalid(format!(
                "必须给出 `{ARG_TEXT}` 或 `{ARG_DATA_BASE64}` 之一作为写入内容"
            )));
        }
    };
    // 形状错误在工具层就拒掉，避免把脏数据一路送到协议层；写方向超限必须显式报错。
    let decoded = BASE64.decode(data_base64.as_bytes()).map_err(|error| {
        ToolError::invalid(format!("`{ARG_DATA_BASE64}` 不是合法 base64：{error}"))
    })?;
    if decoded.len() > MAX_LEN_USIZE {
        return Err(ToolError::api(
            "SFTP_TOO_LARGE",
            format!("单块写入 {} 字节，上限 {} 字节；请按 offset 分块写", decoded.len(), MAX_LEN),
        ));
    }

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_WRITE.to_owned(),
            params: json!({
                ARG_SESSION_ID: session_id,
                ARG_PATH: path,
                ARG_OFFSET: offset,
                ARG_TRUNCATE: truncate,
                ARG_DATA_BASE64: data_base64,
            }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_WRITE,
        session_id,
        bytes = decoded.len(),
        offset,
        truncate,
        "写入 SFTP 文件片段"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[
            (FIELD_SESSION_ID, json!(session_id)),
            (FIELD_PATH, json!(path)),
            (FIELD_OFFSET, json!(offset)),
            (FIELD_BYTES, json!(decoded.len())),
            (FIELD_TRUNCATE, json!(truncate)),
        ],
    )))
}

/// 新建远端目录。
pub async fn run_mkdir(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let path = Args::new(args).required_str(ARG_PATH)?;

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_MKDIR.to_owned(),
            params: json!({ ARG_SESSION_ID: session_id, ARG_PATH: path }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_MKDIR,
        session_id,
        path = %path,
        "新建 SFTP 目录"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[(FIELD_SESSION_ID, json!(session_id)), (FIELD_PATH, json!(path))],
    )))
}

/// 删除远端文件或目录；`isDir` 必填且与远端类型一致，不让模型靠猜。
pub async fn run_remove(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let path = reader.required_str(ARG_PATH)?;
    let is_dir = reader
        .optional_bool(ARG_IS_DIR)?
        .ok_or_else(|| ToolError::invalid(format!("缺少必填参数 `{ARG_IS_DIR}`")))?;

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_REMOVE.to_owned(),
            params: json!({
                ARG_SESSION_ID: session_id,
                ARG_PATH: path,
                ARG_IS_DIR: is_dir,
            }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_REMOVE,
        session_id,
        path = %path,
        is_dir,
        "删除 SFTP 对象"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[
            (FIELD_SESSION_ID, json!(session_id)),
            (FIELD_PATH, json!(path)),
            (FIELD_IS_DIR, json!(is_dir)),
        ],
    )))
}

/// 重命名 / 移动远端对象；是否允许覆盖由服务端语义决定。
pub async fn run_rename(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let from = reader.required_str(ARG_FROM)?;
    let to = reader.required_str(ARG_TO)?;

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_RENAME.to_owned(),
            params: json!({ ARG_SESSION_ID: session_id, ARG_FROM: from, ARG_TO: to }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SFTP_RENAME,
        session_id,
        from = %from,
        to = %to,
        "重命名 SFTP 对象"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[(FIELD_SESSION_ID, json!(session_id)), (FIELD_FROM, json!(from)), (FIELD_TO, json!(to))],
    )))
}

#[cfg(test)]
#[path = "remote_sftp_tests.rs"]
mod tests;
