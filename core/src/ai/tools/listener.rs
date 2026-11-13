//! `listener_control`：启动或停止监听器。
//!
//! 单进程形态下没有 HTTP 路由可打：动作字符串先在这里解析成
//! [`ListenerAction`]，再作为 [`CoreCommand::ListenerControl`] 的字段
//! 直接交给核心。核心侧不需要再分辨 `listener.start` / `listener.stop`
//! 两条命令名，也不用解析 JSON 参数。
//!
//! 应答字段与原 REST 版本保持一致（`name` / `action` / `result`），
//! 模型侧看到的输出形状不变。

use serde_json::{Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::runtime::{CoreCommand, CoreDispatch, ListenerAction};

/// 参数名：监听器名称。
const ARG_NAME: &str = "name";
/// 参数名：启停动作。
const ARG_ACTION: &str = "action";

/// 启动动作关键字。
pub const ACTION_START: &str = "start";
/// 停止动作关键字。
pub const ACTION_STOP: &str = "stop";

/// 执行一次监听器启停。
pub async fn run(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let name = reader.required_str(ARG_NAME)?;
    let action = parse_action(reader.required_str(ARG_ACTION)?)?;

    let data =
        core.dispatch(CoreCommand::ListenerControl { name: name.to_owned(), action }).await?;

    Ok(ToolOutcome::text(json!({
        "name": name,
        "action": action.as_str(),
        "result": data,
    })))
}

/// 把模型传入的动作字符串解析成强类型枚举。
///
/// 非法值在派发之前就被挡住，核心侧不必再校验一次。
fn parse_action(raw: &str) -> Result<ListenerAction, ToolError> {
    match raw {
        ACTION_START => Ok(ListenerAction::Start),
        ACTION_STOP => Ok(ListenerAction::Stop),
        other => {
            Err(ToolError::invalid(format!("参数 `action` 只能是 start 或 stop，收到 {other:?}")))
        }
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
    ///
    /// 本工具的测试只关心两件事：动作解析结果和下发字段是否原样。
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
            Box::pin(async { Err(ToolError::not_found("监听器工具不读 loot")) })
        }
    }

    /// start 必须派发 Start，并原样带回名称与动作。
    #[tokio::test]
    async fn start_dispatches_start_action() {
        let core = ScriptedCore::new(vec![json!({ "running": true })]);

        let outcome =
            run(&core, &json!({ "name": "http-main", "action": "start" })).await.expect("启动成功");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::ListenerControl {
                name: "http-main".to_owned(),
                action: ListenerAction::Start,
            }]
        );
        assert_eq!(outcome.structured["name"], "http-main");
        assert_eq!(outcome.structured["action"], "start");
        assert_eq!(outcome.structured["result"]["running"], true);
    }

    /// stop 必须派发 Stop。
    #[tokio::test]
    async fn stop_dispatches_stop_action() {
        let core = ScriptedCore::new(vec![json!({ "running": false })]);

        run(&core, &json!({ "name": "http-main", "action": "stop" })).await.expect("停止成功");

        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::ListenerControl {
                name: "http-main".to_owned(),
                action: ListenerAction::Stop,
            }]
        );
    }

    /// 非法动作在派发前就被拒绝，核心一条命令都收不到。
    #[tokio::test]
    async fn invalid_action_is_rejected_without_dispatch() {
        let core = ScriptedCore::new(Vec::new());

        let error = run(&core, &json!({ "name": "http-main", "action": "restart" }))
            .await
            .expect_err("非法动作");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 缺少 name 时报参数错误，同样不派发。
    #[tokio::test]
    async fn missing_name_is_rejected_without_dispatch() {
        let core = ScriptedCore::new(Vec::new());

        let error = run(&core, &json!({ "action": "start" })).await.expect_err("缺少名称");

        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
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
                Box::pin(async { Err(ToolError::new("API_ERROR", "监听器不存在")) })
            }

            fn read_loot<'a>(
                &'a self,
                _loot_id: i64,
            ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
                Box::pin(async { Err(ToolError::not_found("监听器工具不读 loot")) })
            }
        }

        let error = run(&FailingCore, &json!({ "name": "http-main", "action": "start" }))
            .await
            .expect_err("应失败");

        assert_eq!(error.code, "API_ERROR");
        assert_eq!(error.message, "监听器不存在");
    }
}
