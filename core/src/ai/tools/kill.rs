//! `agent_kill`：注销 agent。
//!
//! 三种语义对应旧服务端 `DELETE /agents/{id}` 的三种模式：
//! - `graceful`：只下发终止命令，等 agent 自己退出；
//! - `force`：下发终止命令后立即删除服务端记录；
//! - `deregister`：不下发命令，只删除服务端记录（离线 agent 专用）。
//!
//! 离线 agent 收不到终止命令，`graceful` 会让记录一直残留。因此默认模式
//! 下会先查一次列表：目标是离线状态时自动降级为 `deregister`，避免模型
//! 选错模式后「审计成功但列表一条没少」。
//!
//! 单进程形态下不再拼 REST 请求：查询与注销都是 [`CoreCommand`] 的枚举
//! 变体，核心侧直接调业务函数。

use serde_json::{Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::runtime::{AgentKillMode, CoreCommand, CoreDispatch};

/// 默认模式：只下发终止命令。
pub const MODE_GRACEFUL: &str = "graceful";
/// 强制模式：下发终止命令后立即删除服务端记录。
pub const MODE_FORCE: &str = "force";
/// 仅注销模式：不下发命令，只删除服务端记录。
pub const MODE_DEREGISTER: &str = "deregister";

/// 参数名：注销模式。
const ARG_MODE: &str = "mode";

/// 列表项里的 agent ID 字段名（旧 REST `ApiAgentInfo` 的序列化名）。
const FIELD_AGENT_ID: &str = "AgentID";
/// 列表项里的在线状态字段名。
const FIELD_ACTIVE: &str = "Active";

/// 执行一次注销。
pub async fn run(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let requested = reader.optional_str(ARG_MODE)?.unwrap_or(MODE_GRACEFUL);
    let mode = parse_mode(requested)?;

    // 只有 graceful 需要判断在线状态：force 与 deregister 本身就会删记录。
    // 查询失败（None）时保持原模式，不阻断注销。
    let auto_downgraded =
        mode == AgentKillMode::Graceful && lookup_active(core, &agent).await == Some(false);
    let effective = if auto_downgraded { AgentKillMode::Deregister } else { mode };

    let data =
        core.dispatch(CoreCommand::AgentKill { agent_id: agent.clone(), mode: effective }).await?;

    Ok(ToolOutcome::text(json!({
        "agent": agent,
        "mode_requested": mode.as_str(),
        "mode_effective": effective.as_str(),
        "auto_downgraded": auto_downgraded,
        "result": data,
    })))
}

/// 把模型传入的模式字符串解析成强类型枚举。
///
/// 单独抽出来是为了让「非法模式」在派发之前就被挡住，核心侧不必再校验。
fn parse_mode(raw: &str) -> Result<AgentKillMode, ToolError> {
    match raw {
        MODE_GRACEFUL => Ok(AgentKillMode::Graceful),
        MODE_FORCE => Ok(AgentKillMode::Force),
        MODE_DEREGISTER => Ok(AgentKillMode::Deregister),
        other => Err(ToolError::invalid(format!(
            "参数 `mode` 只能是 graceful / force / deregister，收到 {other:?}"
        ))),
    }
}

/// 查询目标 agent 是否在线。
///
/// 列表里的 `AgentID` 是十进制数字，工具参数已被归一化成 8 位大写十六进制，
/// 这里把数字转成同一种形状再比较。列表读取失败或找不到目标时返回 `None`。
async fn lookup_active(core: &dyn CoreDispatch, agent_id: &str) -> Option<bool> {
    let list = core.dispatch(CoreCommand::AgentList).await.ok()?;
    let items = list.as_array()?;
    items.iter().find_map(|item| {
        let id = match item.get(FIELD_AGENT_ID) {
            Some(Value::Number(number)) => number.as_u64().map(|value| format!("{value:08X}")),
            Some(Value::String(text)) => Some(
                text.trim().trim_start_matches("0x").trim_start_matches("0X").to_ascii_uppercase(),
            ),
            _ => None,
        }?;
        if id != agent_id {
            return None;
        }
        item.get(FIELD_ACTIVE).and_then(Value::as_bool)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;

    /// 脚本化核心替身：按顺序回放应答，并记录收到的命令。
    ///
    /// 它只验证一件事：注销工具在什么情况下查列表、最终下发的模式是什么。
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
            Box::pin(async { Err(ToolError::not_found("注销工具不读 loot")) })
        }
    }

    /// 列表查询恒失败的核心替身，用于验证「查不到就按原模式继续」。
    struct BrokenListCore;

    impl CoreDispatch for BrokenListCore {
        fn dispatch<'a>(
            &'a self,
            _command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            Box::pin(async { Err(ToolError::new("API_ERROR", "列表不可用")) })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async { Err(ToolError::not_found("注销工具不读 loot")) })
        }
    }

    /// 离线目标从 graceful 自动降级为 deregister。
    #[tokio::test]
    async fn offline_agent_downgrades_to_deregister() {
        let core = ScriptedCore::new(vec![
            json!([{ "AgentID": 1, "Active": false }]),
            json!({ "deleted": true }),
        ]);

        let outcome = run(&core, &json!({ "agent": "00000001" })).await.expect("注销成功");

        assert_eq!(
            core.take_seen(),
            vec![
                CoreCommand::AgentList,
                CoreCommand::AgentKill {
                    agent_id: "00000001".to_owned(),
                    mode: AgentKillMode::Deregister,
                },
            ]
        );
        assert_eq!(outcome.structured["auto_downgraded"], true);
        assert_eq!(outcome.structured["mode_requested"], "graceful");
        assert_eq!(outcome.structured["mode_effective"], "deregister");
    }

    /// 在线目标保持 graceful，不降级。
    #[tokio::test]
    async fn online_agent_keeps_graceful() {
        let core = ScriptedCore::new(vec![
            json!([{ "AgentID": 1, "Active": true }]),
            json!({ "deleted": false }),
        ]);

        let outcome = run(&core, &json!({ "agent": "00000001" })).await.expect("注销成功");

        assert_eq!(
            core.take_seen(),
            vec![
                CoreCommand::AgentList,
                CoreCommand::AgentKill {
                    agent_id: "00000001".to_owned(),
                    mode: AgentKillMode::Graceful,
                },
            ]
        );
        assert_eq!(outcome.structured["auto_downgraded"], false);
    }

    /// force 本身就会删记录，无需先查列表。
    #[tokio::test]
    async fn force_skips_list_lookup() {
        let core = ScriptedCore::new(vec![json!({ "deleted": true })]);

        run(&core, &json!({ "agent": "00000001", "mode": "force" })).await.expect("注销成功");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::AgentKill {
                agent_id: "00000001".to_owned(),
                mode: AgentKillMode::Force,
            }]
        );
    }

    /// 非法模式在派发前就被拒绝，核心一条命令都收不到。
    #[tokio::test]
    async fn invalid_mode_is_rejected_without_dispatch() {
        let core = ScriptedCore::new(Vec::new());

        let error = run(&core, &json!({ "agent": "00000001", "mode": "nuke" }))
            .await
            .expect_err("非法模式");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 列表查询失败时按原模式继续，不阻断注销。
    #[tokio::test]
    async fn list_failure_keeps_requested_mode() {
        struct CountingCore {
            /// 记录收到的命令。
            seen: Mutex<Vec<CoreCommand>>,
        }

        impl CoreDispatch for CountingCore {
            fn dispatch<'a>(
                &'a self,
                command: CoreCommand,
            ) -> DispatchFuture<'a, Result<Value, ToolError>> {
                let is_list = command == CoreCommand::AgentList;
                self.seen.lock().expect("命令记录锁未中毒").push(command);
                Box::pin(async move {
                    if is_list {
                        Err(ToolError::new("API_ERROR", "列表不可用"))
                    } else {
                        Ok(json!({ "deleted": false }))
                    }
                })
            }

            fn read_loot<'a>(
                &'a self,
                _loot_id: i64,
            ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
                Box::pin(async { Err(ToolError::not_found("注销工具不读 loot")) })
            }
        }

        let core = CountingCore { seen: Mutex::new(Vec::new()) };
        let outcome = run(&core, &json!({ "agent": "00000001" })).await.expect("注销成功");

        assert_eq!(outcome.structured["auto_downgraded"], false);
        assert_eq!(
            *core.seen.lock().expect("命令记录锁未中毒"),
            vec![
                CoreCommand::AgentList,
                CoreCommand::AgentKill {
                    agent_id: "00000001".to_owned(),
                    mode: AgentKillMode::Graceful,
                },
            ]
        );
    }

    /// 字符串形式的列表 ID（十进制或带 0x 前缀）也能对上目标。
    #[tokio::test]
    async fn string_list_ids_are_normalized() {
        let core = ScriptedCore::new(vec![
            json!([
                { "AgentID": "0x00000002", "Active": true },
                { "AgentID": "00000001", "Active": false },
            ]),
            json!({ "deleted": true }),
        ]);

        let outcome = run(&core, &json!({ "agent": "00000001" })).await.expect("注销成功");

        assert_eq!(outcome.structured["mode_effective"], "deregister");
    }

    /// 列表里找不到目标时视为未知，保持原模式。
    #[tokio::test]
    async fn missing_agent_keeps_requested_mode() {
        let core = ScriptedCore::new(vec![json!([]), json!({ "deleted": false })]);

        let outcome = run(&core, &json!({ "agent": "00000001" })).await.expect("注销成功");

        assert_eq!(outcome.structured["auto_downgraded"], false);
        assert_eq!(outcome.structured["mode_effective"], "graceful");
    }

    /// 未使用的替身只为编译期校验 trait 可实现，不参与断言。
    #[tokio::test]
    async fn broken_core_type_compiles() {
        let core = BrokenListCore;
        let error = core.dispatch(CoreCommand::AgentList).await.expect_err("固定失败");
        assert_eq!(error.code, "API_ERROR");
    }
}
