//! `smartlink_api`：内部会话命令的通用通道。
//!
//! 其余工具只覆盖高频动作（执行命令、传文件、注销 agent、启停监听器）；
//! 本工具把低频命令面交给模型：监听器管理、载荷构建、loot、凭据和任务。
//!
//! 单进程形态下不再有 REST 中间件：命令名先过白名单，参数归一化后解析成
//! 强类型 [`CoreCommand`] 变体，再由核心直接分发到对应业务方法。模型无法
//! 凭空试出未实现的内部命令。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::ListenerConfig;
use serde_json::{Map, Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::runtime::{
    AgentKillMode, CoreCommand, CoreDispatch, CredentialListParams, JobListParams, ListenerAction,
    LootFilterParams, LootQueryParams, TransferListParams, normalize_listener_name,
    parse_agent_task_info, parse_credential_create_params,
};
use super::{Args, coerce_agent_id};

/// 允许调用的会话命令白名单。
///
/// 单用户形态下已删除：`operator.*`（无 RBAC 与登录）、`session_activity.*`
/// （无多会话活动流）、`ai.*`（AI 自身存储走核心内部接口）、`agent.groups` /
/// `agent.set_groups`（无分组）、`listener.access` / `listener.set_access`
/// （无访问控制）。不在表里的命令直接拒绝，避免模型猜测未实现或内部专用的命令。
pub const ALLOWED_COMMANDS: &[&str] = &[
    // 服务状态与配置
    "status",
    "debug.server_logs",
    "paths",
    // agent 生命周期与命令
    "agent.list",
    "agent.show",
    "agent.exec",
    "agent.output",
    "agent.task",
    "agent.task_status",
    "agent.kill",
    "agent.upload",
    "agent.download",
    "agent.packet_ring",
    "agent.upload_init",
    "agent.upload_chunk",
    "agent.upload_commit",
    "agent.upload_status",
    "agent.upload_cancel",
    // 监听器
    "listener.list",
    "listener.show",
    "listener.create",
    "listener.update",
    "listener.start",
    "listener.stop",
    "listener.delete",
    "listener.mark",
    "listener.reload_tls",
    // 载荷构建
    "payload.list",
    "payload.build",
    "payload.job",
    "payload.download",
    "payload.capabilities",
    "payload.import",
    "payload.build_script",
    "payload.delete",
    // 两种拼写都是历史别名，服务端均可识别
    "payload_cache.flush",
    "payload-cache.flush",
    // loot / 凭据 / 任务
    "loot.list",
    "loot.show",
    "loot.download",
    "loot.query",
    "loot.delete",
    "credential.list",
    "credential.create",
    "credential.show",
    "job.list",
    "job.show",
    // 文件传输记录
    "transfer.list",
    "transfer.clear",
    "transfer.delete",
];

/// 参数名：会话命令。
const ARG_COMMAND: &str = "command";
/// 参数名：命令自己的参数对象。
const ARG_ARGS: &str = "args";
/// 参数名：agent、loot、凭据、载荷等对象 ID。
const ARG_ID: &str = "id";
/// 参数名：任务查询里的 agent ID。
const ARG_AGENT_ID: &str = "agent_id";
/// 参数名：listener 名称。
const ARG_NAME: &str = "name";
/// 参数名：listener.mark 的启停别名。
const ARG_MARK: &str = "mark";
/// 参数名：agent 侧远端路径。
const ARG_REMOTE_PATH: &str = "remote_path";
/// 参数名：上传会话 ID。
const ARG_UPLOAD_ID: &str = "upload_id";
/// 参数名：上传声明大小。
const ARG_SIZE_BYTES: &str = "size_bytes";
/// 参数名：上传分块偏移。
const ARG_OFFSET: &str = "offset";
/// 参数名：上传分块 base64 正文。
const ARG_DATA: &str = "data";
/// 参数名：agent 命令正文。
const ARG_EXEC_COMMAND: &str = "command";
/// 参数名：agent 命令 ID。
const ARG_COMMAND_ID: &str = "command_id";
/// 参数名：同步等待开关。
const ARG_WAIT: &str = "wait";
/// 参数名：等待超时秒数。
const ARG_TIMEOUT_SECS: &str = "timeout_secs";
/// 参数名：任务号。
const ARG_TASK_ID: &str = "task_id";
/// 参数名：注销模式。
const ARG_KILL_MODE: &str = "mode";
/// 参数名：注销快捷强制开关。
const ARG_FORCE: &str = "force";
/// 参数名：增量输出游标。
const ARG_SINCE: &str = "since";
/// 参数名：封包环帧数。
const ARG_RING_FRAMES: &str = "n";
/// 参数名：base64 上传内容。
const ARG_CONTENT_BASE64: &str = "content_base64";
/// 参数名：本机源文件路径。
const ARG_LOCAL_PATH: &str = "local_path";
/// 参数名：日志行数。
const ARG_LINES: &str = "lines";
/// 参数名：TLS 证书链 PEM。
const ARG_CERT_PEM: &str = "cert_pem";
/// 参数名：TLS 私钥 PEM。
const ARG_KEY_PEM: &str = "key_pem";
/// 参数名：payload 绑定 listener。
const ARG_LISTENER: &str = "listener";
/// 参数名：payload 目标架构。
const ARG_ARCH: &str = "arch";
/// 参数名：payload 输出格式。
const ARG_FORMAT: &str = "format";
/// 参数名：payload 目标 agent 类型。
const ARG_AGENT: &str = "agent";
/// 参数名：payload 构建 sleep 秒数。
const ARG_SLEEP: &str = "sleep";
/// 参数名：payload 构建任务 ID。
const ARG_JOB_ID: &str = "job_id";
/// 参数名：payload 导入产物 base64。
const ARG_ARTIFACT_BASE64: &str = "artifact_base64";
/// 参数名：payload 导入产物名。
const ARG_PAYLOAD_NAME: &str = "name";
/// 参数名：loot.query 排序 token。
const ARG_ORDER: &str = "order";
/// 参数名：job 查询的 request ID。
const ARG_REQUEST_ID: &str = "request_id";

/// 执行一条会话命令并原样返回 `data`。
pub async fn run(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let command = reader.required_str(ARG_COMMAND)?;

    if !ALLOWED_COMMANDS.contains(&command) {
        return Err(ToolError::invalid(format!(
            "不支持的命令 `{command}`；可用命令：{}",
            ALLOWED_COMMANDS.join(", ")
        )));
    }

    // `args` 缺省按空对象处理，允许 `status`、`*.list` 这类无参命令。
    let params = match args.get(ARG_ARGS) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(ToolError::invalid("参数 `args` 必须是 JSON 对象")),
    };

    let params = normalize_params(command, params)?;
    let typed = build_command(command, &Value::Object(params))?;
    let data = core.dispatch(typed).await?;

    Ok(ToolOutcome::text(json!({
        "command": command,
        "result": data,
    })))
}

/// 把模型常犯的 ID 写法归一化成服务端接受的形状。
///
/// - agent 相关命令：`id` 统一成 8 位大写十六进制；
/// - `job.show`：`agent_id` 同样处理；
/// - loot / 凭据 / 载荷 / 传输记录：`id` 必须是字符串，数字会被 serde 拒绝。
fn normalize_params(
    command: &str,
    mut params: Map<String, Value>,
) -> Result<Map<String, Value>, ToolError> {
    if command.starts_with("agent.")
        && let Some(value) = params.get(ARG_ID).cloned()
    {
        params.insert(ARG_ID.to_owned(), Value::String(coerce_agent_id(&value)?));
    }

    if command == "job.show"
        && let Some(value) = params.get(ARG_AGENT_ID).cloned()
    {
        params.insert(ARG_AGENT_ID.to_owned(), Value::String(coerce_agent_id(&value)?));
    }

    // 这些接口的路径参数由核心按字符串解析，数字形态会被拒绝。
    if matches!(
        command,
        "credential.show"
            | "loot.show"
            | "loot.download"
            | "loot.delete"
            | "payload.download"
            | "payload.delete"
            | "transfer.delete"
    ) && let Some(Value::Number(number)) = params.get(ARG_ID)
    {
        params.insert(ARG_ID.to_owned(), Value::String(number.to_string()));
    }

    Ok(params)
}

/// 按命令名把已归一化的 JSON 参数解析成强类型核心命令。
fn build_command(command: &str, params: &Value) -> Result<CoreCommand, ToolError> {
    let command = match command {
        "status" => CoreCommand::ServerStatus,
        "paths" => CoreCommand::ServerPaths,
        "debug.server_logs" => CoreCommand::ServerLogs { lines: parse_optional_lines(params)? },
        "agent.list" => CoreCommand::AgentList,
        "agent.show" => CoreCommand::AgentShow { agent_id: required_agent_id(params)? },
        "agent.exec" => CoreCommand::AgentExec {
            agent_id: required_agent_id(params)?,
            command: required_string(params, ARG_EXEC_COMMAND)?,
            command_id: optional_string(params, ARG_COMMAND_ID),
            wait: optional_bool(params, ARG_WAIT).unwrap_or(false),
            timeout_secs: optional_u64(params, ARG_TIMEOUT_SECS).unwrap_or(0),
        },
        "agent.output" => CoreCommand::AgentOutput {
            agent_id: required_agent_id(params)?,
            since: optional_i64(params, ARG_SINCE),
        },
        "agent.task" => CoreCommand::AgentTask { info: parse_agent_task_info(params)? },
        "agent.task_status" => CoreCommand::AgentTaskStatus {
            agent_id: required_agent_id(params)?,
            task_id: required_string(params, ARG_TASK_ID)?,
        },
        "agent.kill" => {
            let agent_id = required_agent_id(params)?;
            let mode = AgentKillMode::parse(
                optional_string(params, ARG_KILL_MODE).as_deref(),
                optional_bool(params, ARG_FORCE),
            )?;
            CoreCommand::AgentKill { agent_id, mode }
        }
        "agent.upload" => {
            let agent_id = required_agent_id(params)?;
            let remote_path = required_string(params, ARG_REMOTE_PATH)?;
            let content_base64 = required_string(params, ARG_CONTENT_BASE64)?;
            let content = BASE64.decode(content_base64.as_bytes()).map_err(|error| {
                ToolError::invalid(format!("content_base64 不是合法 base64：{error}"))
            })?;
            CoreCommand::AgentUpload { agent_id, remote_path, content }
        }
        "agent.download" => CoreCommand::AgentDownload {
            agent_id: required_agent_id(params)?,
            remote_path: required_string(params, ARG_REMOTE_PATH)?,
        },
        "agent.packet_ring" => CoreCommand::AgentPacketRing {
            agent_id: required_agent_id(params)?,
            n: optional_u64(params, ARG_RING_FRAMES),
        },
        "agent.upload_init" => {
            let agent_id = required_agent_id(params)?;
            let remote_path = required_string(params, ARG_REMOTE_PATH)?;
            let remote_path = remote_path.trim().to_owned();
            if remote_path.is_empty() {
                return Err(ToolError::invalid("remote_path 不能为空"));
            }
            let size_bytes = params
                .get(ARG_SIZE_BYTES)
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::invalid(format!("缺少整数参数 `{ARG_SIZE_BYTES}`")))?;
            let local_path = optional_string(params, ARG_LOCAL_PATH).unwrap_or_default();
            CoreCommand::AgentUploadInit { agent_id, remote_path, size_bytes, local_path }
        }
        "agent.upload_chunk" => CoreCommand::AgentUploadChunk {
            agent_id: required_agent_id(params)?,
            upload_id: required_string(params, ARG_UPLOAD_ID)?,
            offset: params
                .get(ARG_OFFSET)
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::invalid(format!("缺少整数参数 `{ARG_OFFSET}`")))?,
            data_base64: required_string(params, ARG_DATA)?,
        },
        "agent.upload_commit" => CoreCommand::AgentUploadCommit {
            agent_id: required_agent_id(params)?,
            upload_id: required_string(params, ARG_UPLOAD_ID)?,
        },
        "agent.upload_status" => CoreCommand::AgentUploadStatus {
            agent_id: required_agent_id(params)?,
            upload_id: required_string(params, ARG_UPLOAD_ID)?,
        },
        "agent.upload_cancel" => CoreCommand::AgentUploadCancel {
            agent_id: required_agent_id(params)?,
            upload_id: required_string(params, ARG_UPLOAD_ID)?,
        },
        "listener.list" => CoreCommand::ListenerList,
        "listener.show" => CoreCommand::ListenerShow { name: required_listener_name(params)? },
        "listener.create" => {
            let config = parse_listener_config(params.clone())?;
            CoreCommand::ListenerCreate { config }
        }
        "listener.update" => {
            let name = required_listener_name(params)?;
            let mut config_value = params.clone();
            if let Some(object) = config_value.as_object_mut() {
                object.remove(ARG_NAME);
            }
            let config = parse_listener_config(config_value)?;
            CoreCommand::ListenerUpdate { name, config }
        }
        "listener.start" => CoreCommand::ListenerControl {
            name: required_listener_name(params)?,
            action: ListenerAction::Start,
        },
        "listener.stop" => CoreCommand::ListenerControl {
            name: required_listener_name(params)?,
            action: ListenerAction::Stop,
        },
        "listener.delete" => CoreCommand::ListenerDelete { name: required_listener_name(params)? },
        "listener.mark" => {
            let name = required_listener_name(params)?;
            let mark = required_str(params, ARG_MARK)?;
            let action = ListenerAction::parse_mark(mark)?;
            CoreCommand::ListenerMark { name, action }
        }
        "listener.reload_tls" => CoreCommand::ListenerReloadTls {
            name: required_listener_name(params)?,
            cert_pem: required_string(params, ARG_CERT_PEM)?,
            key_pem: required_string(params, ARG_KEY_PEM)?,
        },
        "payload.list" => CoreCommand::PayloadList,
        "payload.build" => CoreCommand::PayloadBuild {
            listener: required_string(params, ARG_LISTENER)?,
            arch: required_string(params, ARG_ARCH)?,
            format: required_string(params, ARG_FORMAT)?,
            agent: optional_string(params, ARG_AGENT),
            sleep: params.get(ARG_SLEEP).and_then(Value::as_u64),
        },
        "payload.job" => CoreCommand::PayloadJob { job_id: required_string(params, ARG_JOB_ID)? },
        "payload.download" => CoreCommand::PayloadDownload { id: required_string(params, ARG_ID)? },
        "payload.capabilities" => CoreCommand::PayloadCapabilities,
        "payload.import" => CoreCommand::PayloadImport {
            listener: required_string(params, ARG_LISTENER)?,
            artifact_base64: required_string(params, ARG_ARTIFACT_BASE64)?,
            name: optional_string(params, ARG_PAYLOAD_NAME),
        },
        "payload.build_script" => {
            CoreCommand::PayloadBuildScript { listener: required_string(params, ARG_LISTENER)? }
        }
        "payload.delete" => CoreCommand::PayloadDelete { id: required_string(params, ARG_ID)? },
        "payload_cache.flush" | "payload-cache.flush" => CoreCommand::PayloadCacheFlush,
        "loot.list" => CoreCommand::LootListFiltered { params: parse_loot_filter(params) },
        "loot.query" => CoreCommand::LootQuery {
            params: LootQueryParams {
                filter: parse_loot_filter(params),
                order: optional_string(params, ARG_ORDER),
            },
        },
        "loot.show" => CoreCommand::LootShow { id: parse_loot_read_id(params)? },
        "loot.download" => CoreCommand::LootDownload { id: parse_loot_read_id(params)? },
        "loot.delete" => CoreCommand::LootDelete { id: parse_object_id(params)? },
        "credential.list" => CoreCommand::CredentialList { params: parse_credential_list(params) },
        "credential.create" => {
            CoreCommand::CredentialCreate { params: parse_credential_create_params(params)? }
        }
        "credential.show" => CoreCommand::CredentialShow { id: parse_object_id(params)? },
        "job.list" => CoreCommand::JobList { params: parse_job_list(params) },
        "job.show" => CoreCommand::JobShow {
            agent_id: required_string(params, ARG_AGENT_ID)?,
            request_id: required_string(params, ARG_REQUEST_ID)?,
        },
        "transfer.list" => CoreCommand::TransferList { params: parse_transfer_list(params) },
        "transfer.clear" => CoreCommand::TransferClear,
        "transfer.delete" => CoreCommand::TransferDelete { id: parse_object_id(params)? },
        _ => return Err(ToolError::invalid(format!("不支持的命令 `{command}`"))),
    };
    Ok(command)
}

/// 读取必填字符串参数；缺省或类型不符统一报缺参错误。
fn required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 读取必填字符串参数并转成拥有所有权的文本。
fn required_string(params: &Value, key: &str) -> Result<String, ToolError> {
    required_str(params, key).map(ToOwned::to_owned)
}

/// 读取必填 agent ID；归一化已在 [`normalize_params`] 阶段完成。
fn required_agent_id(params: &Value) -> Result<String, ToolError> {
    required_string(params, ARG_ID)
}

/// 读取必填 listener 名称并做 trim / 空串校验。
fn required_listener_name(params: &Value) -> Result<String, ToolError> {
    let raw = required_str(params, ARG_NAME)?;
    Ok(normalize_listener_name(raw)?.to_owned())
}

/// 读取可选字符串参数；缺省或类型不符视为未提供。
fn optional_string(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

/// 读取可选整数参数，同时接受 JSON 数字与十进制数字字符串。
fn optional_u32(params: &Value, key: &str) -> Option<u32> {
    let value = params.get(key)?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    value.as_str().and_then(|text| text.trim().parse::<u32>().ok())
}

/// 读取可选无符号整数参数，同时接受 JSON 数字与数字字符串。
fn optional_u64(params: &Value, key: &str) -> Option<u64> {
    let value = params.get(key)?;
    value.as_u64().or_else(|| value.as_str().and_then(|text| text.trim().parse::<u64>().ok()))
}

/// 读取可选有符号整数参数，同时接受 JSON 数字与数字字符串。
fn optional_i64(params: &Value, key: &str) -> Option<i64> {
    let value = params.get(key)?;
    value.as_i64().or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
}

/// 读取可选布尔参数（JSON 布尔与 `"true"` / `"false"` 字符串都接受）。
fn optional_bool(params: &Value, key: &str) -> Option<bool> {
    let value = params.get(key)?;
    if let Some(flag) = value.as_bool() {
        return Some(flag);
    }
    value.as_str().and_then(|text| match text.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

/// 解析 `debug.server_logs` 的可选行数；负数与非整数在工具层直接拒绝。
fn parse_optional_lines(params: &Value) -> Result<Option<u64>, ToolError> {
    match params.get(ARG_LINES) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            number.as_u64().map(Some).ok_or_else(|| ToolError::invalid("lines 必须是非负整数"))
        }
        Some(_) => Err(ToolError::invalid("lines 必须是非负整数")),
    }
}

/// 解析 listener 配置 JSON；反序列化失败按参数错误返回。
fn parse_listener_config(value: Value) -> Result<ListenerConfig, ToolError> {
    serde_json::from_value(value)
        .map_err(|error| ToolError::invalid(format!("listener 配置非法：{error}")))
}

/// 解析 `loot.show` / `loot.download` 的 `id`：数字与数字字符串都接受。
fn parse_loot_read_id(params: &Value) -> Result<i64, ToolError> {
    params
        .get(ARG_ID)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        })
        .ok_or_else(|| ToolError::invalid("缺少整数参数 `id`"))
}

/// 解析对象主键：缺键与非法值使用不同文案，与旧派发层保持一致。
fn parse_object_id(params: &Value) -> Result<i64, ToolError> {
    let value = params.get(ARG_ID).ok_or_else(|| ToolError::invalid("缺少参数 `id`"))?;
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        .ok_or_else(|| ToolError::invalid("参数 `id` 必须是整数"))
}

/// 解析 loot 列表 / 查询共用的过滤与分页参数。
fn parse_loot_filter(params: &Value) -> LootFilterParams {
    LootFilterParams {
        kind: optional_string(params, "kind"),
        agent_id: optional_string(params, "agent_id"),
        name: optional_string(params, "name"),
        file_path: optional_string(params, "file_path"),
        operator: optional_string(params, "operator"),
        command: optional_string(params, "command"),
        since: optional_string(params, "since"),
        until: optional_string(params, "until"),
        limit: optional_u32(params, "limit"),
        offset: optional_u32(params, "offset"),
    }
}

/// 解析凭据列表的过滤与分页参数。
fn parse_credential_list(params: &Value) -> CredentialListParams {
    CredentialListParams {
        agent_id: optional_string(params, "agent_id"),
        name: optional_string(params, "name"),
        operator: optional_string(params, "operator"),
        command: optional_string(params, "command"),
        pattern: optional_string(params, "pattern"),
        since: optional_string(params, "since"),
        until: optional_string(params, "until"),
        limit: optional_u32(params, "limit"),
        offset: optional_u32(params, "offset"),
    }
}

/// 解析 job 列表的过滤与分页参数。
fn parse_job_list(params: &Value) -> JobListParams {
    JobListParams {
        agent_id: optional_string(params, "agent_id"),
        request_id: optional_string(params, "request_id"),
        operator: optional_string(params, "operator"),
        command: optional_string(params, "command"),
        task_id: optional_string(params, "task_id"),
        command_id: optional_u32(params, "command_id"),
        limit: optional_u32(params, "limit"),
        offset: optional_u32(params, "offset"),
    }
}

/// 解析传输历史的过滤与分页参数。
fn parse_transfer_list(params: &Value) -> TransferListParams {
    TransferListParams {
        agent_id: optional_string(params, "agent_id"),
        direction: optional_string(params, "direction"),
        status: optional_string(params, "status"),
        limit: optional_u32(params, "limit"),
        offset: optional_u32(params, "offset"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;

    /// 脚本化核心替身：按顺序回放应答，并记录收到的命令。
    struct ScriptedCore {
        /// 待回放的应答；用完再派发会 panic，说明工具多调了一条命令。
        replies: Mutex<VecDeque<Value>>,
        /// 按调用顺序记录的命令。
        seen: Mutex<Vec<CoreCommand>>,
    }

    impl ScriptedCore {
        /// 按应答序列构造替身。
        fn new(replies: Vec<Value>) -> Self {
            Self { replies: Mutex::new(replies.into()), seen: Mutex::new(Vec::new()) }
        }

        /// 取走已记录的命令。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }
    }

    impl CoreDispatch for ScriptedCore {
        fn dispatch<'a>(
            &'a self,
            command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            self.seen.lock().expect("命令记录锁未中毒").push(command);
            let reply = self
                .replies
                .lock()
                .expect("应答队列锁未中毒")
                .pop_front()
                .expect("脚本未提供足够应答");
            Box::pin(async move { Ok(reply) })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async { Err(ToolError::not_found("通用通道不读 loot")) })
        }
    }

    /// 十进制数字与十进制字符串都转成十六进制；十六进制字符串原样保留。
    #[test]
    fn agent_id_is_normalized() {
        assert_eq!(coerce_agent_id(&json!(1)).expect("数字"), "00000001");
        assert_eq!(coerce_agent_id(&json!("3381883385")).expect("十进制"), "C99371F9");
        assert_eq!(coerce_agent_id(&json!("deadbeef")).expect("十六进制"), "DEADBEEF");
        assert_eq!(coerce_agent_id(&json!("0x1A")).expect("0x 前缀"), "0000001A");
        assert!(coerce_agent_id(&json!(-1)).is_err());
        assert!(coerce_agent_id(&json!("not-hex")).is_err());
    }

    /// 无参命令派发空对象，应答字段原样带回。
    #[tokio::test]
    async fn status_dispatches_empty_params() {
        let core = ScriptedCore::new(vec![json!({ "ok": true })]);

        let outcome = run(&core, &json!({ "command": "status" })).await.expect("查询状态");

        assert_eq!(core.take_seen(), vec![CoreCommand::ServerStatus]);
        assert_eq!(outcome.structured["command"], "status");
        assert_eq!(outcome.structured["result"]["ok"], true);
    }

    /// agent 的十进制 ID 在派发前被归一化成 8 位大写十六进制。
    #[tokio::test]
    async fn agent_ids_are_normalized_before_dispatch() {
        let core = ScriptedCore::new(vec![json!({ "AgentID": "C99371F9" })]);

        run(&core, &json!({ "command": "agent.show", "args": { "id": "3381883385" } }))
            .await
            .expect("查询 agent");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::AgentShow { agent_id: "C99371F9".to_owned() }]
        );
    }

    /// `job.show` 的 `agent_id` 也走同一套归一化。
    #[tokio::test]
    async fn job_agent_id_is_normalized() {
        let core = ScriptedCore::new(vec![json!({ "status": "ok" })]);

        run(
            &core,
            &json!({
                "command": "job.show",
                "args": { "agent_id": 1, "request_id": "42" }
            }),
        )
        .await
        .expect("查询任务");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::JobShow {
                agent_id: "00000001".to_owned(),
                request_id: "42".to_owned(),
            }]
        );
    }

    /// 不在白名单里的命令在派发前就被拒绝，核心一条命令都收不到。
    #[tokio::test]
    async fn unknown_command_is_rejected_without_dispatch() {
        let core = ScriptedCore::new(Vec::new());

        let error = run(&core, &json!({ "command": "shell.eval" })).await.expect_err("未知命令");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 已删除的命令（RBAC、会话活动流、AI 自管理、agent 分组、监听器访问控制）不能再被调用。
    #[tokio::test]
    async fn removed_command_groups_are_rejected() {
        let core = ScriptedCore::new(Vec::new());

        for command in [
            "operator.list",
            "session_activity.list",
            "ai.status",
            "agent.groups",
            "agent.set_groups",
            "listener.access",
            "listener.set_access",
        ] {
            let error = run(&core, &json!({ "command": command })).await.expect_err("命令应已删除");
            assert_eq!(error.code, "INVALID_ARGS");
        }
        assert!(core.take_seen().is_empty());
    }

    /// `args` 必须是对象；数组、字符串等形态直接报参数错误。
    #[tokio::test]
    async fn params_must_be_object() {
        let core = ScriptedCore::new(Vec::new());

        let error = run(&core, &json!({ "command": "status", "args": [1, 2] }))
            .await
            .expect_err("参数类型错误");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 按对象 ID 操作的命令，数字 id 要变成字符串（核心按字符串解析）。
    #[test]
    fn object_ids_become_strings() {
        for command in ["loot.show", "loot.download", "loot.delete", "credential.show"] {
            let mut params = Map::new();
            params.insert(ARG_ID.to_owned(), json!(42));
            let normalized = normalize_params(command, params).expect("归一化");
            assert_eq!(normalized.get(ARG_ID), Some(&json!("42")), "命令 {command}");
        }
    }

    /// loot.query 不带 id，参数原样透传。
    #[test]
    fn loot_query_keeps_params() {
        let mut params = Map::new();
        params.insert("order".to_owned(), json!("captured_desc"));
        params.insert("limit".to_owned(), json!(20));
        let normalized = normalize_params("loot.query", params).expect("归一化");
        assert_eq!(normalized.get("order"), Some(&json!("captured_desc")));
        assert_eq!(normalized.get("limit"), Some(&json!(20)));
    }

    /// 白名单必须覆盖全部命令且没有重复项。
    #[test]
    fn whitelist_is_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for command in ALLOWED_COMMANDS {
            assert!(seen.insert(*command), "重复命令 {command}");
        }
    }

    /// 核心返回的错误必须原样带出，不能被替换成通用错误。
    #[tokio::test]
    async fn core_failure_keeps_code_and_message() {
        struct FailingCore;

        impl CoreDispatch for FailingCore {
            fn dispatch<'a>(
                &'a self,
                _command: CoreCommand,
            ) -> DispatchFuture<'a, Result<Value, ToolError>> {
                Box::pin(async { Err(ToolError::new("API_ERROR", "监听器未配置")) })
            }

            fn read_loot<'a>(
                &'a self,
                _loot_id: i64,
            ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
                Box::pin(async { Err(ToolError::not_found("通用通道不读 loot")) })
            }
        }

        let error =
            run(&FailingCore, &json!({ "command": "listener.list" })).await.expect_err("应失败");

        assert_eq!(error.code, "API_ERROR");
        assert_eq!(error.message, "监听器未配置");
    }
    /// 执行一条命令并返回派发后的强类型命令与工具结果 JSON。
    async fn dispatch_once(command: &str, args: Value) -> (CoreCommand, Value) {
        let core = ScriptedCore::new(vec![json!({ "ok": true })]);
        let outcome = run(&core, &json!({ "command": command, "args": args }))
            .await
            .unwrap_or_else(|error| panic!("{command} 必须成功：{error:?}"));
        let mut seen = core.take_seen();
        assert_eq!(seen.len(), 1, "{command} 必须派发恰好一条命令");
        assert_eq!(outcome.structured["command"], command, "回包必须回显命令名");
        (seen.remove(0), outcome.structured)
    }

    /// listener.create / listener.update 共用的完整配置参数。
    fn sample_listener_params() -> Value {
        json!({
            "name": "alpha",
            "protocol": "http",
            "config": {
                "name": "alpha",
                "hosts": ["10.0.0.5"],
                "host_bind": "0.0.0.0",
                "host_rotation": "random",
                "port_bind": 8080,
                "port_conn": 443,
                "secure": false,
            },
        })
    }

    /// 白名单里的每条命令都必须映射到对应强类型 `CoreCommand` 变体。
    #[tokio::test]
    async fn every_whitelisted_command_maps_to_typed_variant() {
        let listener_params = sample_listener_params();
        let listener_config = parse_listener_config(listener_params.clone()).expect("示例配置");
        let mut update_config_value = listener_params.clone();
        update_config_value.as_object_mut().expect("示例配置是对象").remove(ARG_NAME);
        let update_config = parse_listener_config(update_config_value).expect("示例更新配置");
        let task_args = json!({
            "task": { "DemonID": "0000002A", "CommandID": "15", "CommandLine": "ls ." }
        });
        let task_info = parse_agent_task_info(&task_args).expect("示例任务体");

        let cases: Vec<(&str, Value, CoreCommand)> = vec![
            ("status", json!({}), CoreCommand::ServerStatus),
            ("paths", json!({}), CoreCommand::ServerPaths),
            (
                "debug.server_logs",
                json!({ "lines": 10 }),
                CoreCommand::ServerLogs { lines: Some(10) },
            ),
            ("agent.list", json!({}), CoreCommand::AgentList),
            (
                "agent.show",
                json!({ "id": 1 }),
                CoreCommand::AgentShow { agent_id: "00000001".to_owned() },
            ),
            (
                "agent.exec",
                json!({
                    "id": "1",
                    "command": "whoami",
                    "command_id": "2510",
                    "wait": "true",
                    "timeout_secs": "15"
                }),
                CoreCommand::AgentExec {
                    agent_id: "00000001".to_owned(),
                    command: "whoami".to_owned(),
                    command_id: Some("2510".to_owned()),
                    wait: true,
                    timeout_secs: 15,
                },
            ),
            (
                "agent.output",
                json!({ "id": "1", "since": "42" }),
                CoreCommand::AgentOutput { agent_id: "00000001".to_owned(), since: Some(42) },
            ),
            ("agent.task", task_args, CoreCommand::AgentTask { info: task_info }),
            (
                "agent.task_status",
                json!({ "id": "1", "task_id": "task-1" }),
                CoreCommand::AgentTaskStatus {
                    agent_id: "00000001".to_owned(),
                    task_id: "task-1".to_owned(),
                },
            ),
            (
                "agent.kill",
                json!({ "id": "1", "mode": "force" }),
                CoreCommand::AgentKill {
                    agent_id: "00000001".to_owned(),
                    mode: AgentKillMode::Force,
                },
            ),
            (
                "agent.upload",
                json!({ "id": "1", "remote_path": "/tmp/a", "content_base64": "aGk=" }),
                CoreCommand::AgentUpload {
                    agent_id: "00000001".to_owned(),
                    remote_path: "/tmp/a".to_owned(),
                    content: b"hi".to_vec(),
                },
            ),
            (
                "agent.download",
                json!({ "id": "1", "remote_path": "/tmp/a" }),
                CoreCommand::AgentDownload {
                    agent_id: "00000001".to_owned(),
                    remote_path: "/tmp/a".to_owned(),
                },
            ),
            (
                "agent.packet_ring",
                json!({ "id": "1", "n": "7" }),
                CoreCommand::AgentPacketRing { agent_id: "00000001".to_owned(), n: Some(7) },
            ),
            (
                "agent.upload_init",
                json!({ "id": "1", "remote_path": " /tmp/a ", "size_bytes": 10 }),
                CoreCommand::AgentUploadInit {
                    agent_id: "00000001".to_owned(),
                    remote_path: "/tmp/a".to_owned(),
                    size_bytes: 10,
                    local_path: String::new(),
                },
            ),
            (
                "agent.upload_chunk",
                json!({ "id": "1", "upload_id": "u1", "offset": 4, "data": "aGk=" }),
                CoreCommand::AgentUploadChunk {
                    agent_id: "00000001".to_owned(),
                    upload_id: "u1".to_owned(),
                    offset: 4,
                    data_base64: "aGk=".to_owned(),
                },
            ),
            (
                "agent.upload_commit",
                json!({ "id": "1", "upload_id": "u1" }),
                CoreCommand::AgentUploadCommit {
                    agent_id: "00000001".to_owned(),
                    upload_id: "u1".to_owned(),
                },
            ),
            (
                "agent.upload_status",
                json!({ "id": "1", "upload_id": "u1" }),
                CoreCommand::AgentUploadStatus {
                    agent_id: "00000001".to_owned(),
                    upload_id: "u1".to_owned(),
                },
            ),
            (
                "agent.upload_cancel",
                json!({ "id": "1", "upload_id": "u1" }),
                CoreCommand::AgentUploadCancel {
                    agent_id: "00000001".to_owned(),
                    upload_id: "u1".to_owned(),
                },
            ),
            ("listener.list", json!({}), CoreCommand::ListenerList),
            (
                "listener.show",
                json!({ "name": " alpha " }),
                CoreCommand::ListenerShow { name: "alpha".to_owned() },
            ),
            (
                "listener.create",
                listener_params.clone(),
                CoreCommand::ListenerCreate { config: listener_config },
            ),
            (
                "listener.update",
                listener_params,
                CoreCommand::ListenerUpdate { name: "alpha".to_owned(), config: update_config },
            ),
            (
                "listener.start",
                json!({ "name": "alpha" }),
                CoreCommand::ListenerControl {
                    name: "alpha".to_owned(),
                    action: ListenerAction::Start,
                },
            ),
            (
                "listener.stop",
                json!({ "name": "alpha" }),
                CoreCommand::ListenerControl {
                    name: "alpha".to_owned(),
                    action: ListenerAction::Stop,
                },
            ),
            (
                "listener.delete",
                json!({ "name": "alpha" }),
                CoreCommand::ListenerDelete { name: "alpha".to_owned() },
            ),
            (
                "listener.mark",
                json!({ "name": "alpha", "mark": "online" }),
                CoreCommand::ListenerMark {
                    name: "alpha".to_owned(),
                    action: ListenerAction::Start,
                },
            ),
            (
                "listener.reload_tls",
                json!({ "name": "alpha", "cert_pem": "CERT", "key_pem": "KEY" }),
                CoreCommand::ListenerReloadTls {
                    name: "alpha".to_owned(),
                    cert_pem: "CERT".to_owned(),
                    key_pem: "KEY".to_owned(),
                },
            ),
            ("payload.list", json!({}), CoreCommand::PayloadList),
            (
                "payload.build",
                json!({
                    "listener": "alpha",
                    "arch": "x64",
                    "format": "exe",
                    "agent": "specter",
                    "sleep": 5
                }),
                CoreCommand::PayloadBuild {
                    listener: "alpha".to_owned(),
                    arch: "x64".to_owned(),
                    format: "exe".to_owned(),
                    agent: Some("specter".to_owned()),
                    sleep: Some(5),
                },
            ),
            (
                "payload.job",
                json!({ "job_id": "j1" }),
                CoreCommand::PayloadJob { job_id: "j1".to_owned() },
            ),
            (
                "payload.download",
                json!({ "id": 7 }),
                CoreCommand::PayloadDownload { id: "7".to_owned() },
            ),
            ("payload.capabilities", json!({}), CoreCommand::PayloadCapabilities),
            (
                "payload.import",
                json!({ "listener": "alpha", "artifact_base64": "AAAA" }),
                CoreCommand::PayloadImport {
                    listener: "alpha".to_owned(),
                    artifact_base64: "AAAA".to_owned(),
                    name: None,
                },
            ),
            (
                "payload.build_script",
                json!({ "listener": "alpha" }),
                CoreCommand::PayloadBuildScript { listener: "alpha".to_owned() },
            ),
            (
                "payload.delete",
                json!({ "id": 7 }),
                CoreCommand::PayloadDelete { id: "7".to_owned() },
            ),
            ("payload_cache.flush", json!({}), CoreCommand::PayloadCacheFlush),
            ("payload-cache.flush", json!({}), CoreCommand::PayloadCacheFlush),
            (
                "loot.list",
                json!({ "kind": "screenshot", "agent_id": "2A", "limit": "20", "offset": 5 }),
                CoreCommand::LootListFiltered {
                    params: LootFilterParams {
                        kind: Some("screenshot".to_owned()),
                        agent_id: Some("2A".to_owned()),
                        limit: Some(20),
                        offset: Some(5),
                        ..LootFilterParams::default()
                    },
                },
            ),
            ("loot.show", json!({ "id": 7 }), CoreCommand::LootShow { id: 7 }),
            ("loot.download", json!({ "id": "7" }), CoreCommand::LootDownload { id: 7 }),
            (
                "loot.query",
                json!({ "order": "captured_desc", "kind": "credential", "limit": 10 }),
                CoreCommand::LootQuery {
                    params: LootQueryParams {
                        filter: LootFilterParams {
                            kind: Some("credential".to_owned()),
                            limit: Some(10),
                            ..LootFilterParams::default()
                        },
                        order: Some("captured_desc".to_owned()),
                    },
                },
            ),
            ("loot.delete", json!({ "id": 7 }), CoreCommand::LootDelete { id: 7 }),
            (
                "credential.list",
                json!({ "agent_id": "2A", "pattern": "pw", "limit": 10 }),
                CoreCommand::CredentialList {
                    params: CredentialListParams {
                        agent_id: Some("2A".to_owned()),
                        pattern: Some("pw".to_owned()),
                        limit: Some(10),
                        ..CredentialListParams::default()
                    },
                },
            ),
            (
                "credential.create",
                json!({
                    "name": " n ",
                    "content": "secret",
                    "port": "445",
                    "metadata": { "custom": 1 }
                }),
                CoreCommand::CredentialCreate {
                    params: parse_credential_create_params(&json!({
                        "name": " n ",
                        "content": "secret",
                        "port": "445",
                        "metadata": { "custom": 1 }
                    }))
                    .expect("合法凭据参数"),
                },
            ),
            ("credential.show", json!({ "id": 7 }), CoreCommand::CredentialShow { id: 7 }),
            (
                "job.list",
                json!({
                    "agent_id": "2A",
                    "request_id": "0x2A",
                    "command_id": "15",
                    "limit": "10"
                }),
                CoreCommand::JobList {
                    params: JobListParams {
                        agent_id: Some("2A".to_owned()),
                        request_id: Some("0x2A".to_owned()),
                        command_id: Some(15),
                        limit: Some(10),
                        ..JobListParams::default()
                    },
                },
            ),
            (
                "job.show",
                json!({ "agent_id": 1, "request_id": "42" }),
                CoreCommand::JobShow {
                    agent_id: "00000001".to_owned(),
                    request_id: "42".to_owned(),
                },
            ),
            (
                "transfer.list",
                json!({ "agent_id": "2A", "direction": "upload", "limit": "10" }),
                CoreCommand::TransferList {
                    params: TransferListParams {
                        agent_id: Some("2A".to_owned()),
                        direction: Some("upload".to_owned()),
                        limit: Some(10),
                        ..TransferListParams::default()
                    },
                },
            ),
            ("transfer.clear", json!({}), CoreCommand::TransferClear),
            ("transfer.delete", json!({ "id": 7 }), CoreCommand::TransferDelete { id: 7 }),
        ];

        let mut covered: Vec<&str> = cases.iter().map(|(command, _, _)| *command).collect();
        covered.sort_unstable();
        let mut expected: Vec<&str> = ALLOWED_COMMANDS.to_vec();
        expected.sort_unstable();
        assert_eq!(covered, expected, "测试表必须覆盖白名单里的全部命令");

        for (command, args, expected) in cases {
            let (got, structured) = dispatch_once(command, args).await;
            assert_eq!(got, expected, "{command} 解析出的强类型变体不符");
            assert_eq!(structured["result"]["ok"], true);
        }
    }

    /// 参数校验仍在工具层完成，错误文案保持不变且不会派发命令。
    #[tokio::test]
    async fn parameter_validation_errors_keep_messages_without_dispatch() {
        let cases = [
            ("debug.server_logs", json!({ "lines": -1 }), "lines"),
            ("agent.download", json!({ "id": "00000001" }), "remote_path"),
            (
                "agent.upload",
                json!({ "id": "00000001", "remote_path": "/tmp/a", "content_base64": "%%%" }),
                "content_base64",
            ),
            (
                "listener.create",
                json!({ "protocol": "http", "config": { "name": "alpha" } }),
                "listener 配置非法",
            ),
            ("listener.mark", json!({ "name": "alpha", "mark": "pause" }), "不支持的 mark"),
            ("loot.show", json!({}), "缺少整数参数 `id`"),
            ("loot.delete", json!({}), "缺少参数 `id`"),
            ("transfer.delete", json!({ "id": "abc" }), "参数 `id` 必须是整数"),
        ];

        for (command, args, expected_text) in cases {
            let core = ScriptedCore::new(Vec::new());
            let error = run(&core, &json!({ "command": command, "args": args }))
                .await
                .expect_err("参数错误必须被拒绝");
            assert_eq!(error.code, "INVALID_ARGS", "{command}");
            assert!(
                error.message.contains(expected_text),
                "{command} 错误文案应包含 {expected_text:?}：{}",
                error.message
            );
            assert!(core.take_seen().is_empty(), "{command} 不应派发命令");
        }
    }
}
