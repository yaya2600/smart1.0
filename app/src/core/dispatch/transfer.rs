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
use smartlink_core::database::{TransferFilter, TransferRecord, TransferStatus};
use smartlink_core::{execute_agent_task, next_task_id, now_rfc3339, parse_agent_id};
use tracing::{info, warn};

use super::{Core, DEFAULT_PAGE_LIMIT, LOCAL_ACTOR, MAX_PAGE_LIMIT};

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

/// 文件传输记录读取失败时返回给 AI 工具的错误码。
const TRANSFER_READ_FAILED: &str = "TRANSFER_READ_FAILED";

/// 传输记录删除失败时返回给 AI 工具的错误码。
const TRANSFER_DELETE_FAILED: &str = "TRANSFER_DELETE_FAILED";

/// 清空传输历史失败时返回给 AI 工具的错误码。
const TRANSFER_CLEAR_FAILED: &str = "TRANSFER_CLEAR_FAILED";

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

/// 直接按原始字节把文件上传到 agent 侧路径（零 Base64 编解码）。
pub(crate) async fn upload_bytes(
    core: &Core,
    agent_id: &str,
    remote_path: &str,
    content: &[u8],
) -> Result<Value, ToolError> {
    let parsed_agent_id = parse_agent_id(agent_id)
        .map_err(|error| ToolError::invalid(format!("agent_id 不合法：{error}")))?;
    let trimmed_remote = remote_path.trim();
    if trimmed_remote.is_empty() {
        return Err(ToolError::invalid("远端目标路径不能为空"));
    }
    if content.is_empty() {
        return Err(ToolError::invalid("上传内容为空"));
    }
    let _agent = core
        .agents
        .get(parsed_agent_id)
        .await
        .ok_or_else(|| ToolError::not_found(format!("agent `{agent_id}` 不存在")))?;

    let task_id = next_task_id();
    let created_at = now_rfc3339();
    let command_line = format!("upload {trimmed_remote}");
    let jobs = smartlink_core::agent_tasks::upload::build_upload_jobs_from_bytes(
        trimmed_remote,
        content,
        &task_id,
        &created_at,
        LOCAL_ACTOR,
        &command_line,
    )
    .map_err(|error| ToolError::api(AGENT_TASK_FAILED, error.to_string()))?;

    let queued_jobs = jobs.len();
    for job in jobs {
        core.agents
            .enqueue_job(parsed_agent_id, job)
            .await
            .map_err(|error| ToolError::api(AGENT_TASK_FAILED, error.to_string()))?;
    }

    let task = AgentTaskInfo {
        task_id: task_id.clone(),
        command_line,
        demon_id: format!("{parsed_agent_id:0width$X}", width = DEMON_ID_HEX_WIDTH),
        command_id: u32::from(DemonCommand::CommandFs).to_string(),
        sub_command: Some(UPLOAD_SUB_COMMAND.to_owned()),
        ..AgentTaskInfo::default()
    };
    core.bus.broadcast(red_cell_common::operator::OperatorMessage::AgentTask(Message {
        head: task_head(),
        info: task,
    }));

    info!(
        agent_id = %agent_id,
        task_id = %task_id,
        bytes = content.len(),
        queued_jobs,
        "agent 原始字节上传任务已入队"
    );

    Ok(json!({ "task_id": task_id, "queued_jobs": queued_jobs }))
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

/// `agent.upload` / `agent.download` 的 agent ID 参数名。
///
/// 与 `agents.rs` 和 AI 工具白名单统一用 `id`；工具层已把它归一成
/// 8 位大写十六进制字符串，这里只按字符串读取。
const AGENT_ID_PARAM: &str = "id";

/// `agent.upload` 的远端路径参数名。
const REMOTE_PATH_PARAM: &str = "remote_path";

/// `agent.upload` 的正文参数名；内容是标准 base64，两层编码由本模块拼装。
const CONTENT_BASE64_PARAM: &str = "content_base64";

/// 会话命令入口：上传、下载、传输历史列表、清空、删除。
///
/// `agent.upload` / `agent.download` 与 `core/src/ai/tools/api.rs` 的
/// `ALLOWED_COMMANDS` 对应：工具白名单承诺可调，分发层就必须有实现。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "agent.upload" => upload_by_param(core, params).await,
        "agent.download" => download_by_param(core, params).await,
        "transfer.list" => list(core, params).await,
        "transfer.clear" => clear(core).await,
        "transfer.delete" => delete(core, params).await,
        _ => return None,
    };
    Some(out)
}

/// `agent.upload` 的参数包装：`{id, remote_path, content_base64}`。
async fn upload_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = param_required_str(params, AGENT_ID_PARAM)?;
    let remote_path = param_required_str(params, REMOTE_PATH_PARAM)?;
    let content_base64 = param_required_str(params, CONTENT_BASE64_PARAM)?;
    agent_upload(core, agent_id, remote_path, content_base64).await
}

/// `agent.download` 的参数包装：`{id, remote_path}`。
async fn download_by_param(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = param_required_str(params, AGENT_ID_PARAM)?;
    let remote_path = param_required_str(params, REMOTE_PATH_PARAM)?;
    agent_download(core, agent_id, remote_path).await
}

/// 读取必填字符串参数；缺省或类型不符时给出带参数名的错误。
fn param_required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 读取可选字符串参数；缺省或类型不符时视为「不过滤」。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// 读取可选整数参数（同时接受 JSON 数字与数字字符串）。
fn param_opt_u32(params: &Value, key: &str) -> Option<u32> {
    let value = params.get(key)?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    value.as_str().and_then(|text| text.trim().parse::<u32>().ok())
}

/// 十六进制 `u32` 解析：允许可选 `0x` 前缀，空串与非法字符返回 `None`。
fn parse_hex_u32(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

/// 校验传输方向过滤值：只接受 `upload` / `download`，空串与缺省视为不过滤。
///
/// 拼错时明确报参数错误，而不是静默返回空列表——后者会让调用方以为
/// 「这段时间没有传输」，把真实问题掩盖成「没数据」。
fn normalize_direction_filter(raw: Option<&str>) -> Result<Option<String>, ToolError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| match value {
            "upload" | "download" => Ok(value.to_owned()),
            other => Err(ToolError::invalid(format!(
                "direction `{other}` 不合法，只允许 upload / download"
            ))),
        })
        .transpose()
}

/// 校验传输状态过滤值：取值必须与 [`TransferStatus::as_str`] 完全一致。
///
/// 允许值从枚举现取，避免这里再抄一份字符串后与数据库层漂移；
/// 大小写也按存储值严格匹配，`Success` 不算合法输入。
fn normalize_status_filter(raw: Option<&str>) -> Result<Option<String>, ToolError> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            let allowed = [
                TransferStatus::Pending.as_str(),
                TransferStatus::Running.as_str(),
                TransferStatus::Success.as_str(),
                TransferStatus::Failed.as_str(),
                TransferStatus::Cancelled.as_str(),
            ];
            if allowed.contains(&value) {
                Ok(value.to_owned())
            } else {
                Err(ToolError::invalid(format!(
                    "status `{value}` 不合法，只允许 {}",
                    allowed.join(" / ")
                )))
            }
        })
        .transpose()
}

/// 按旧 `TransferQuery` 的口径分页列出传输历史。
///
/// `total` 用不带分页的同一组过滤条件单独计数，前端据此算总页数；
/// 分页下推给 SQL，不把整表拉到内存再切片。
async fn list(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_id = param_opt_str(params, "agent_id")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|raw| {
            parse_hex_u32(raw)
                .ok_or_else(|| ToolError::invalid(format!("agent id `{raw}` 不是合法十六进制")))
        })
        .transpose()?;

    // 方向只认两个数据库值；拼错时明确报参数错误，而不是静默返回空列表。
    let direction = normalize_direction_filter(param_opt_str(params, "direction"))?;

    // 状态取值与 `TransferStatus::as_str()` 对齐，避免两处各写一份字符串。
    let status = normalize_status_filter(param_opt_str(params, "status"))?;

    let limit =
        param_opt_u32(params, "limit").unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
    let offset = param_opt_u32(params, "offset").unwrap_or(0);

    // 先构造不带分页的过滤条件，计数与分页查询共用，避免两处条件漂移。
    let base = TransferFilter { agent_id, direction, status, limit: None, offset: None };
    let repo = core.db.transfers();
    let total = repo.count(&base).await.map_err(|error| {
        ToolError::api(TRANSFER_READ_FAILED, format!("统计传输历史失败：{error}"))
    })?;
    let filter =
        TransferFilter { limit: Some(i64::from(limit)), offset: Some(i64::from(offset)), ..base };
    let rows = repo.list(&filter).await.map_err(|error| {
        ToolError::api(TRANSFER_READ_FAILED, format!("读取传输历史失败：{error}"))
    })?;

    let items: Vec<Value> = rows.into_iter().map(summarize).collect();
    Ok(json!({ "total": total, "limit": limit, "offset": offset, "items": items }))
}

/// 把一条传输记录压成旧 `TransferSummary` 形状。
fn summarize(record: TransferRecord) -> Value {
    json!({
        // 主键在库里一定存在；`unwrap_or_default()` 只是让类型收敛成 i64。
        "id": record.id.unwrap_or_default(),
        // agent id 统一 8 位大写十六进制，与 agent 列表、任务回显一致。
        "agent_id": format!("{:08X}", record.agent_id),
        "direction": record.direction,
        "local_path": record.local_path,
        "remote_path": record.remote_path,
        "size_bytes": record.size_bytes,
        "transferred_bytes": record.transferred_bytes,
        "status": record.status,
        "error": record.error,
        "task_id": record.task_id,
        "operator": record.operator,
        "created_at": record.created_at,
        "finished_at": record.finished_at,
    })
}

/// 清空全部传输历史，返回删除条数。
async fn clear(core: &Core) -> Result<Value, ToolError> {
    let deleted = core.db.transfers().clear().await.map_err(|error| {
        ToolError::api(TRANSFER_CLEAR_FAILED, format!("清空传输历史失败：{error}"))
    })?;
    info!(deleted, "传输历史已清空");
    Ok(json!({ "deleted": deleted }))
}

/// 删除单条传输历史。
///
/// 旧 REST 成功时返回 204 无正文；单进程通道统一返回 JSON，
/// 让 AI 工具不必为一条命令单独处理「空 body」分支。
async fn delete(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = parse_transfer_id(params)?;
    let repo = core.db.transfers();
    if repo
        .get(id)
        .await
        .map_err(|error| {
            ToolError::api(TRANSFER_READ_FAILED, format!("读取传输记录 {id} 失败：{error}"))
        })?
        .is_none()
    {
        return Err(ToolError::not_found(format!("传输记录 {id} 不存在")));
    }
    let deleted = repo.delete(id).await.map_err(|error| {
        ToolError::api(TRANSFER_DELETE_FAILED, format!("删除传输记录 {id} 失败：{error}"))
    })?;
    if !deleted {
        // 查到又被并发删掉：按「不存在」回报，避免返回成功造成误解。
        warn!(id, "传输记录在删除时已不存在");
        return Err(ToolError::not_found(format!("传输记录 {id} 不存在")));
    }
    info!(id, "传输记录已删除");
    Ok(json!({ "deleted": id }))
}

/// 解析 `transfer.delete` 的 `id`：数字与数字字符串都接受。
fn parse_transfer_id(params: &Value) -> Result<i64, ToolError> {
    let value = params.get("id").ok_or_else(|| ToolError::invalid("缺少参数 `id`"))?;
    if let Some(number) = value.as_i64() {
        return Ok(number);
    }
    value
        .as_str()
        .and_then(|text| text.trim().parse::<i64>().ok())
        .ok_or_else(|| ToolError::invalid("参数 `id` 必须是整数"))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use smartlink_core::database::{TransferRecord, TransferStatus};

    use super::{
        normalize_direction_filter, normalize_status_filter, param_opt_str, param_opt_u32,
        parse_hex_u32, parse_transfer_id, summarize,
    };

    /// 构造字段齐全的传输记录；用例只改自己关心的字段。
    fn sample_transfer_record() -> TransferRecord {
        TransferRecord {
            id: Some(7),
            agent_id: 0x2A,
            direction: "upload".to_owned(),
            local_path: "C:/tmp/a.txt".to_owned(),
            remote_path: "C:/Windows/Temp/a.txt".to_owned(),
            size_bytes: Some(1024),
            transferred_bytes: 512,
            status: "running".to_owned(),
            error: None,
            task_id: Some("0000002A".to_owned()),
            operator: Some("local".to_owned()),
            created_at: "2026-11-15T00:00:00Z".to_owned(),
            finished_at: None,
        }
    }

    /// 数字与数字字符串都接受，负数保留符号。
    #[test]
    fn parse_transfer_id_accepts_numbers_and_numeric_strings() {
        assert_eq!(parse_transfer_id(&json!({ "id": 42 })).unwrap(), 42);
        assert_eq!(parse_transfer_id(&json!({ "id": " 42 " })).unwrap(), 42);
        assert_eq!(parse_transfer_id(&json!({ "id": -3 })).unwrap(), -3);
    }

    /// 缺键、浮点、布尔、null 与纯文本都按参数错误拒绝。
    #[test]
    fn parse_transfer_id_rejects_missing_and_non_integer_values() {
        for params in [
            json!({}),
            json!({ "id": 1.5 }),
            json!({ "id": true }),
            json!({ "id": null }),
            json!({ "id": "abc" }),
            json!({ "id": "3.0" }),
        ] {
            let error = parse_transfer_id(&params).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
        }
        assert!(parse_transfer_id(&json!({})).unwrap_err().message.contains("`id`"));
    }

    /// 方向过滤：缺省与空白视为不过滤，已知值去掉首尾空白后透传。
    #[test]
    fn normalize_direction_filter_accepts_known_values_and_blank() {
        assert!(normalize_direction_filter(None).unwrap().is_none());
        assert!(normalize_direction_filter(Some("   ")).unwrap().is_none());
        assert_eq!(normalize_direction_filter(Some("upload")).unwrap(), Some("upload".to_owned()));
        assert_eq!(
            normalize_direction_filter(Some(" download ")).unwrap(),
            Some("download".to_owned())
        );
    }

    /// 未知方向必须报错并带上原值，不能静默返回空列表。
    #[test]
    fn normalize_direction_filter_rejects_unknown_value() {
        let error = normalize_direction_filter(Some("sideways")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("sideways"));
    }

    /// 五个数据库状态值全部放行；大小写必须与存储值一致。
    #[test]
    fn normalize_status_filter_accepts_every_documented_status() {
        for status in [
            TransferStatus::Pending,
            TransferStatus::Running,
            TransferStatus::Success,
            TransferStatus::Failed,
            TransferStatus::Cancelled,
        ] {
            let normalized = normalize_status_filter(Some(status.as_str())).unwrap();
            assert_eq!(normalized.as_deref(), Some(status.as_str()));
        }
        assert!(normalize_status_filter(Some("  ")).unwrap().is_none());
        assert!(normalize_status_filter(Some("Success")).is_err());
    }

    /// 未知状态报错，且提示里列出全部允许值。
    #[test]
    fn normalize_status_filter_rejects_unknown_value() {
        let error = normalize_status_filter(Some("done")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("done"));
        assert!(error.message.contains("cancelled"));
    }

    /// 摘要保持旧 `TransferSummary` 形状；可选字段缺失折成 null。
    #[test]
    fn summarize_matches_legacy_transfer_summary() {
        let summary = summarize(sample_transfer_record());
        assert_eq!(summary["id"], json!(7));
        assert_eq!(summary["agent_id"], json!("0000002A"));
        assert_eq!(summary["direction"], json!("upload"));
        assert_eq!(summary["local_path"], json!("C:/tmp/a.txt"));
        assert_eq!(summary["remote_path"], json!("C:/Windows/Temp/a.txt"));
        assert_eq!(summary["size_bytes"], json!(1024));
        assert_eq!(summary["transferred_bytes"], json!(512));
        assert_eq!(summary["status"], json!("running"));
        assert_eq!(summary["error"], Value::Null);
        assert_eq!(summary["task_id"], json!("0000002A"));
        assert_eq!(summary["operator"], json!("local"));
        assert_eq!(summary["created_at"], json!("2026-11-15T00:00:00Z"));
        assert_eq!(summary["finished_at"], Value::Null);
    }

    /// 未落库记录的主键折成 0，避免 JSON 里出现 null 让前端多写分支。
    #[test]
    fn summarize_defaults_missing_id_to_zero() {
        let mut record = sample_transfer_record();
        record.id = None;
        assert_eq!(summarize(record)["id"], json!(0));
    }

    /// 本文件的参数解析副本与 jobs 侧同口径，防止两处实现漂移。
    #[test]
    fn param_helpers_share_job_side_semantics() {
        assert_eq!(parse_hex_u32(" 0x2a "), Some(0x2A));
        assert_eq!(parse_hex_u32("0x"), None);
        assert_eq!(param_opt_str(&json!({ "k": "v" }), "k"), Some("v"));
        assert_eq!(param_opt_str(&json!({ "k": 1 }), "k"), None);
        assert_eq!(param_opt_u32(&json!({ "k": " 42 " }), "k"), Some(42));
        assert_eq!(param_opt_u32(&json!({ "k": -1 }), "k"), None);
    }
}
