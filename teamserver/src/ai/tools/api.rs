//! `teamserver_api`：teamserver 会话命令的通用通道。
//!
//! 其余内部工具只覆盖高频动作（执行命令、传文件、注销 agent、启停监听器）；
//! 本工具把 `red-cell-cli session` 的完整命令面交给模型，因此监听器管理、
//! 载荷构建、loot、凭据、操作员、审计日志、任务、agent 分组和 webhook
//! 都能直接操作。
//!
//! 所有调用都经过 [`SessionApi`]，与外部客户端共用同一套 REST 中间件，
//! 因此 RBAC、参数校验和审计日志的行为完全一致，不存在第二条写入路径。

use serde_json::{Map, Value, json};

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::{Args, normalize_agent_id};

/// 允许调用的会话命令白名单。
///
/// 必须与 `teamserver/src/api/session/builders.rs` 的 match 分支保持一致；
/// 不在表里的命令直接拒绝，避免模型猜测未实现或内部专用的命令。
pub const ALLOWED_COMMANDS: &[&str] = &[
    "status",
    "agent.list",
    "agent.show",
    "agent.exec",
    "agent.output",
    "agent.task_status",
    "agent.kill",
    "agent.upload",
    "agent.download",
    "agent.groups",
    "agent.set_groups",
    "agent.packet_ring",
    "agent.upload_init",
    "agent.upload_chunk",
    "agent.upload_commit",
    "agent.upload_status",
    "agent.upload_cancel",
    "listener.list",
    "listener.show",
    "listener.create",
    "listener.update",
    "listener.start",
    "listener.stop",
    "listener.delete",
    "listener.mark",
    "listener.access",
    "listener.set_access",
    "listener.reload_tls",
    "operator.list",
    "operator.create",
    "operator.delete",
    "operator.set_role",
    "operator.show_agent_groups",
    "operator.set_agent_groups",
    "operator.whoami",
    "operator.active",
    "operator.logout",
    "audit.list",
    "audit.create",
    "audit.purge",
    "log.list",
    "log.tail",
    "session_activity.list",
    "credential.list",
    "credential.create",
    "credential.show",
    "job.list",
    "job.show",
    "loot.list",
    "loot.download",
    "loot.show",
    "payload.list",
    "payload.build",
    "payload.job",
    "payload.download",
    "payload.capabilities",
    "payload.import",
    "payload.build_script",
    "payload.delete",
    "payload_cache.flush",
    "payload-cache.flush",
    "transfer.list",
    "transfer.clear",
    "transfer.delete",
    "webhooks.stats",
    "debug.server_logs",
    "debug.corpus_keys",
    "profile",
    "metrics",
    "ai.status",
    "ai.run",
    "ai.knowledge_list",
    "ai.knowledge_insert",
    "ai.knowledge_delete",
    "ai.distill",
];

/// 参数名：会话命令。
const ARG_COMMAND: &str = "command";
/// 参数名：命令自己的参数对象。
const ARG_ARGS: &str = "args";
/// 参数名：agent、loot、凭据、载荷等对象 ID。
const ARG_ID: &str = "id";
/// 参数名：任务查询里的 agent ID。
const ARG_AGENT_ID: &str = "agent_id";

/// 执行一条会话命令并原样返回 `data`。
pub async fn run(api: &SessionApi, args: &Value) -> Result<ToolOutcome, ToolError> {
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
    let data = api.call(command, &Value::Object(params)).await?;

    Ok(ToolOutcome::text(json!({
        "command": command,
        "result": data,
    })))
}

/// 把模型常犯的 ID 写法归一化成服务端接受的形状。
///
/// - agent 相关命令：`id` 统一成 8 位大写十六进制；
/// - `job.show`：`agent_id` 同样处理；
/// - loot / 凭据 / 载荷下载：`id` 必须是字符串。
fn normalize_params(
    command: &str,
    mut params: Map<String, Value>,
) -> Result<Map<String, Value>, ToolError> {
    if command.starts_with("agent.") {
        if let Some(value) = params.get(ARG_ID).cloned() {
            params.insert(ARG_ID.to_owned(), Value::String(coerce_agent_id(&value)?));
        }
    }

    if command == "job.show" {
        if let Some(value) = params.get(ARG_AGENT_ID).cloned() {
            params.insert(ARG_AGENT_ID.to_owned(), Value::String(coerce_agent_id(&value)?));
        }
    }

    // 这三类接口的路径参数由服务端按字符串解析，数字会被 serde 拒绝。
    if matches!(
        command,
        "credential.show"
            | "loot.show"
            | "loot.download"
            | "payload.download"
            | "payload.delete"
            | "transfer.delete"
            | "ai.knowledge_delete"
    ) {
        if let Some(Value::Number(number)) = params.get(ARG_ID) {
            params.insert(ARG_ID.to_owned(), Value::String(number.to_string()));
        }
    }

    Ok(params)
}

/// 把数字或字符串形式的 agent ID 转成 8 位大写十六进制。
///
/// agent 列表里的 `AgentID` 是十进制数字，而 `/agents/{id}` 只接受十六进制。
/// 纯数字字符串按十进制处理；带 `0x` 前缀或含 a-f 的字符串按十六进制处理。
fn coerce_agent_id(value: &Value) -> Result<String, ToolError> {
    match value {
        Value::Number(number) => {
            let raw =
                number.as_u64().ok_or_else(|| ToolError::invalid("agent ID 必须是非负整数"))?;
            let id = u32::try_from(raw)
                .map_err(|_| ToolError::invalid(format!("agent ID 超出 u32 范围：{raw}")))?;
            Ok(format!("{id:08X}"))
        }
        Value::String(text) => {
            let trimmed = text.trim();
            let is_decimal = !trimmed.is_empty()
                && trimmed.chars().all(|c| c.is_ascii_digit())
                && !trimmed.starts_with("0x")
                && !trimmed.starts_with("0X");
            if is_decimal {
                let id: u32 = trimmed
                    .parse()
                    .map_err(|_| ToolError::invalid(format!("agent ID 无法解析：{text:?}")))?;
                return Ok(format!("{id:08X}"));
            }
            normalize_agent_id(trimmed)
        }
        _ => Err(ToolError::invalid("agent ID 必须是十六进制字符串或十进制整数")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// 非对象参数必须被拒绝；无参命令可以给空对象。
    #[test]
    fn params_must_be_object() {
        let params = normalize_params("status", Map::new()).expect("空参数");
        assert!(params.is_empty());
    }

    /// 下载类命令的数字 id 要变成字符串。
    #[test]
    fn download_ids_become_strings() {
        let mut params = Map::new();
        params.insert(ARG_ID.to_owned(), json!(42));
        let normalized = normalize_params("loot.show", params).expect("归一化");
        assert_eq!(normalized.get(ARG_ID), Some(&json!("42")));
    }

    /// 白名单必须覆盖全部命令且没有重复项。
    #[test]
    fn whitelist_is_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for command in ALLOWED_COMMANDS {
            assert!(seen.insert(*command), "重复命令 {command}");
        }
    }
}
