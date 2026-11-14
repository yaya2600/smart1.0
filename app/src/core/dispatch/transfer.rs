//! 文件传输命令：上传、下载、传输历史。
//!
//! 单进程形态下这里不再经过 REST：把一次传输翻译成操作台的
//! `AgentTaskInfo` 消息，交给 `execute_agent_task` 编码成 Demon job 入队，
//! 再把任务号回给上层 AI 工具轮询。job 的字节格式全部由
//! `smartlink_core::agent_tasks` 负责，本文件只做参数拼装。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::demon::DemonCommand;
use red_cell_common::operator::{AgentTaskInfo, EventCode, Message, MessageHead};
use serde_json::{Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::{execute_agent_task, next_task_id, now_rfc3339, parse_agent_id};
use tracing::info;

use super::{Core, LOCAL_ACTOR};

/// 文件系统上传子命令。
///
/// `filesystem_subcommand` 同时接受 `"3"` 与 `"upload"`，这里固定用可读的
/// 名字，便于日志与 UI 回显辨认，也避免两处各写一个数字。
const UPLOAD_SUB_COMMAND: &str = "upload";

/// 文件系统下载子命令；取值口径与上传一致。
const DOWNLOAD_SUB_COMMAND: &str = "download";

/// 上传参数里远端路径与正文之间的分隔符。
///
/// `upload_remote_path` 按第一个分号切、`upload_content` 按第二个分号切，
/// 因此两段必须由本文件拼出；正文本身是 base64，字符集不含分号，天然安全。
const UPLOAD_ARGUMENT_SEPARATOR: char = ';';

/// agent 任务入队失败时返回给 AI 工具的错误码。
const AGENT_TASK_FAILED: &str = "AGENT_TASK_FAILED";

/// 写进 `demon_id` 的十六进制宽度。
///
/// 注册表键、应答消息里的 `DemonID` 都是 8 位大写十六进制，这里保持同一
/// 形状，避免同一条任务在日志与 UI 里出现两种写法。
const DEMON_ID_HEX_WIDTH: usize = 8;

/// 构造操作台 agent 任务消息头。
///
/// 事件族固定为 `Session`（操作台会话事件），子事件由广播时的
/// `OperatorMessage::AgentTask` 决定；时间戳走进程内统一时钟；单用户模式
/// 没有一次性消息，`OneTime` 留空。`User` 会被 `execute_agent_task`
/// 用调用方传入的 actor 覆盖，这里先写入同一个值保持自洽。
fn task_head() -> MessageHead {
    MessageHead {
        event: EventCode::Session,
        user: LOCAL_ACTOR.to_owned(),
        timestamp: now_rfc3339(),
        one_time: String::new(),
    }
}

/// 把一条 agent 任务交给 core 编码并入队，返回实际入队的 job 数量。
///
/// 上传会被拆成若干 MemFile 分块加一条收尾的 `CommandFs/Upload`，所以
/// 返回值可能是多条；下载与普通命令一样只有一条。
async fn enqueue_task(core: &Core, info: AgentTaskInfo) -> Result<usize, ToolError> {
    execute_agent_task(
        &core.agents,
        &core.sockets,
        &core.bus,
        LOCAL_ACTOR,
        Message { head: task_head(), info },
    )
    .await
    .map_err(|error| ToolError::api(AGENT_TASK_FAILED, error.to_string()))
}

/// 把 base64 内容上传到 agent 侧路径。
///
/// 参数形状与 `core/src/agent_tasks/upload.rs` 的解析逻辑一一对应：
/// `Arguments` 是「base64(远端路径);base64(正文)」两段，正文由上层编码好，
/// 这里原样拼进去，不再多解码一次。
pub(super) async fn agent_upload(
    core: &Core,
    agent_id: &str,
    remote_path: &str,
    content_base64: &str,
) -> Result<Value, ToolError> {
    // 先按 Demon 的 agent id 规则解析一次：格式错误当场返回参数错误，
    // 不让它拖到 job 编码阶段才失败。
    let parsed_agent_id = parse_agent_id(agent_id)
        .map_err(|error| ToolError::invalid(format!("agent_id 不合法：{error}")))?;
    let task_id = next_task_id();
    let arguments =
        format!("{}{UPLOAD_ARGUMENT_SEPARATOR}{content_base64}", BASE64.encode(remote_path));

    let task = AgentTaskInfo {
        task_id: task_id.clone(),
        command_line: format!("upload {remote_path}"),
        demon_id: format!("{parsed_agent_id:0width$X}", width = DEMON_ID_HEX_WIDTH),
        command_id: u32::from(DemonCommand::CommandFs).to_string(),
        sub_command: Some(UPLOAD_SUB_COMMAND.to_owned()),
        arguments: Some(arguments),
        ..AgentTaskInfo::default()
    };

    let queued_jobs = enqueue_task(core, task).await?;
    info!(
        agent_id = %agent_id,
        task_id = %task_id,
        queued_jobs,
        "agent 上传任务已入队"
    );

    Ok(json!({ "task_id": task_id, "queued_jobs": queued_jobs }))
}

/// 从 agent 侧路径下载文件。
///
/// 下载分支的 `encode_fs_payload` 会把**整个** `Arguments` 当成一段 base64
/// 解码成路径，因此这里只能放 base64(路径)，不能像上传那样带分隔符或
/// 尾部分号——多一个字符都会让 base64 解码失败。
pub(super) async fn agent_download(
    core: &Core,
    agent_id: &str,
    remote_path: &str,
) -> Result<Value, ToolError> {
    let parsed_agent_id = parse_agent_id(agent_id)
        .map_err(|error| ToolError::invalid(format!("agent_id 不合法：{error}")))?;
    let task_id = next_task_id();

    let task = AgentTaskInfo {
        task_id: task_id.clone(),
        command_line: format!("download {remote_path}"),
        demon_id: format!("{parsed_agent_id:0width$X}", width = DEMON_ID_HEX_WIDTH),
        command_id: u32::from(DemonCommand::CommandFs).to_string(),
        sub_command: Some(DOWNLOAD_SUB_COMMAND.to_owned()),
        arguments: Some(BASE64.encode(remote_path)),
        ..AgentTaskInfo::default()
    };

    let queued_jobs = enqueue_task(core, task).await?;
    info!(
        agent_id = %agent_id,
        task_id = %task_id,
        queued_jobs,
        "agent 下载任务已入队"
    );

    Ok(json!({ "task_id": task_id }))
}
