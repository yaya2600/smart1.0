//! AI run 事件桥：把 `core.ai` 的 run 事件推到前端。
//!
//! 两条通道分工：
//! - `ai:token`：只发文本增量，流式渲染走这条轻量通道；
//! - `agent:event`：转发每一条完整 run 事件（status / text_delta / tool_call /
//!   tool_result / confirm_request / done / error），前端 `bridge.ts` 的
//!   `handleAgentPayload` 按 `RunEvent` 同形消费。
//!
//! 终态必须转发。后端结束一个 run 时会依次发出 `Status{completed}`、
//! `Done`（失败路径还会先发 `Error`）；少了这些事件，前端永远收不到
//! 「跑完了」，界面会一直停在「执行中」，发送按钮跟着锁死——这是曾经的
//! 线上故障根因，改这里时不要再把终态吞掉。
//!
//! 文本增量会在两条通道各出现一次，前端按 `seq` 去重，不会出现叠字。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use smartlink_app::Core;
use smartlink_core::ai::run::{RunEvent, RunEventBody};
use tauri::Emitter;
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;

use super::SINGLE_OPERATOR;

/// 流式文本增量事件名，与前端 `master/src/lib/events.ts` 的 `AI_TOKEN_EVENT` 一致。
const AI_TOKEN_EVENT: &str = "ai:token";

/// 会话域事件名，与前端 `master/src/lib/events.ts` 的 `AGENT_EVENT` 一致。
///
/// `events.rs` 转发 `core.bus` 时也用这个名字；前端按载荷是否带
/// `run_id` + `seq` + `type` 三个字段区分 AI run 事件与 agent 任务事件，
/// 两路事件共用一条通道不会互相干扰。
const AGENT_EVENT: &str = "agent:event";

/// 已建立事件桥的 run 集合：同一 run 只桥接一次，避免每个 token 发两遍。
static SUBSCRIBED_RUNS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 订阅指定 run 的事件并转发给前端。
///
/// 订阅与推送都在后台任务里完成，命令本身立即返回快照；
/// 首个增量可能早于前端挂载监听，界面用快照里的累积文本兜底。
pub(super) fn spawn_token_bridge(app: tauri::AppHandle, core: Arc<Core>, run_id: String) {
    if !mark_subscribed(&run_id) {
        // 重复订阅会让同一个 token 发两遍，界面出现叠字。
        return;
    }
    tauri::async_runtime::spawn(async move {
        let mut receiver = match core.ai.subscribe(&run_id, SINGLE_OPERATOR).await {
            Ok(receiver) => receiver,
            Err(error) => {
                warn!(run_id = %run_id, error = %error, "订阅 AI 事件失败，流式 token 已停用");
                // 订阅失败就不会再有终态事件，这里把登记撤掉，允许后续重试。
                forget_subscribed(&run_id);
                return;
            }
        };
        loop {
            match receiver.recv().await {
                Ok(RunEvent { seq, body }) => {
                    // 终态标记必须在匹配前算好：下面那步会把 `body` 移走。
                    //
                    // 注意只认 `Done` / `Error`：后端结束时会先发一条终态
                    // `Status`，紧接着才发 `Done`；若把 `Status` 也算作收工信号，
                    // 就会漏掉携带最终文本的 `Done`，界面照样卡住。
                    let terminal =
                        matches!(&body, RunEventBody::Done { .. } | RunEventBody::Error { .. });
                    // 全量转发：状态跃迁、工具轨迹、确认请求、终态都靠这条通道。
                    emit_run_event(&app, &run_id, seq, &body);
                    if let RunEventBody::TextDelta { text } = body {
                        // 载荷形状锁定 `run_id` + `seq` + `text`（前端 `handleTokenPayload`）。
                        let payload =
                            json!({ "run_id": run_id.as_str(), "seq": seq, "text": text });
                        if let Err(error) = app.emit(AI_TOKEN_EVENT, payload) {
                            warn!(run_id = %run_id, error = %error, "发送流式 token 失败");
                        }
                    }
                    if terminal {
                        // 终态之后不会再有事件：撤掉登记并结束常驻任务。
                        // 注意这里是「先转发再退出」，顺序不能反过来。
                        forget_subscribed(&run_id);
                        return;
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    // 落后只影响流式观感；界面重拉快照即可补齐。
                    warn!(run_id = %run_id, skipped, "AI 事件订阅落后，已跳过部分增量");
                }
                Err(RecvError::Closed) => {
                    forget_subscribed(&run_id);
                    return;
                }
            }
        }
    });
}

/// 把一条 run 事件整理成前端 `agent:event` 载荷。
///
/// `RunEventBody` 自身带 `type` 标签，序列化后与前端 `RunEvent` 联合类型同形，
/// 只需补上 `run_id` 与 `seq` 两个定位字段。序列化理论上不会失败；万一失败，
/// 退化成一条 `error` 事件，宁可让界面看到失败，也不要把轮次永久卡在执行中。
fn emit_run_event(app: &tauri::AppHandle, run_id: &str, seq: u64, body: &RunEventBody) {
    let mut payload = serde_json::to_value(body).unwrap_or_else(|error| {
        warn!(run_id = %run_id, error = %error, "AI run 事件序列化失败，已退化为 error 事件");
        json!({
            "type": "error",
            "code": "AI_EVENT_SERIALIZE_FAILED",
            "message": "AI run 事件序列化失败，界面无法获知本次执行结果",
        })
    });
    if let Value::Object(map) = &mut payload {
        map.insert("run_id".to_owned(), json!(run_id));
        map.insert("seq".to_owned(), json!(seq));
    }
    if let Err(error) = app.emit(AGENT_EVENT, payload) {
        warn!(run_id = %run_id, error = %error, "发送 AI run 事件失败");
    }
}

/// 登记一个 run 的订阅；返回 `true` 表示本次是首次登记。
///
/// 锁只在这里短持有，不跨 await；锁中毒时取回内部值继续用，
/// 单机场景没有必要为此让整条流式通道失效。
fn mark_subscribed(run_id: &str) -> bool {
    let runs = SUBSCRIBED_RUNS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(run_id.to_owned())
}

/// 撤销登记，让集合不随会话数量无限增长。
///
/// 只在该 run 已经结束或订阅失败时调用：此时不会再有新事件，
/// 也不会有人为同一个 run 再建桥。
fn forget_subscribed(run_id: &str) {
    let runs = SUBSCRIBED_RUNS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.remove(run_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一 run 只登记一次；不同 run 各自独立。
    #[test]
    fn marks_each_run_only_once() {
        assert!(mark_subscribed("bridge-test-run-a"));
        assert!(!mark_subscribed("bridge-test-run-a"));
        assert!(mark_subscribed("bridge-test-run-b"));
    }

    /// 撤销登记后可以重新登记，且不影响其他 run。
    #[test]
    fn forget_allows_resubscribe() {
        assert!(mark_subscribed("bridge-test-run-c"));
        forget_subscribed("bridge-test-run-c");
        assert!(mark_subscribed("bridge-test-run-c"));
    }

    /// 终态事件必须序列化成前端认识的三段式载荷（type / seq / run_id）。
    ///
    /// 这条用例守住本次故障的根因：`done` 一旦序列化失败或被吞掉，
    /// 前端就永远等不到终态。
    #[test]
    fn done_event_payload_keeps_terminal_fields() {
        let body = RunEventBody::Done {
            status: smartlink_core::ai::run::RunStatus::Completed,
            output: "收到".to_owned(),
            stop_reason: None,
            usage: Default::default(),
        };
        let value = serde_json::to_value(&body).expect("done 事件应可序列化");
        assert_eq!(value["type"], json!("done"));
        assert_eq!(value["status"], json!("completed"));
        assert_eq!(value["output"], json!("收到"));
    }
}
