//! `smartlink_api`：内部会话命令的通用通道。
//!
//! 其余工具只覆盖高频动作（执行命令、传文件、注销 agent、启停监听器）；
//! 本工具把低频命令面交给模型：监听器管理、载荷构建、loot、凭据和任务。
//!
//! 单进程形态下不再有 REST 中间件：参数归一化后打包成
//! [`CoreCommand::SessionCommand`]，由核心按命令名分发。命令名先过白名单，
//! 模型无法凭空试出未实现的内部命令。

use serde_json::{Map, Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::runtime::{CoreCommand, CoreDispatch};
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
    "profile",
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
    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: command.to_owned(),
            params: Value::Object(params),
        })
        .await?;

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

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::SessionCommand { command: "status".to_owned(), params: json!({}) }]
        );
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
            vec![CoreCommand::SessionCommand {
                command: "agent.show".to_owned(),
                params: json!({ "id": "C99371F9" }),
            }]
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
            vec![CoreCommand::SessionCommand {
                command: "job.show".to_owned(),
                params: json!({ "agent_id": "00000001", "request_id": "42" }),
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
}
