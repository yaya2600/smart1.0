//! 流式 token 桥：把一个 run 的 `TextDelta` 事件转成 `ai:token` 前端事件。
//!
//! 只有文本增量需要「边说边显示」；状态、工具调用、确认请求都由前端按 `after`
//! 拉快照获取，因此这里刻意不复制第二套状态推送，避免同一状态出现两个真相来源。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::json;
use smartlink_app::Core;
use smartlink_core::ai::run::{RunEvent, RunEventBody};
use tauri::Emitter;
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;

use super::SINGLE_OPERATOR;

/// 流式文本增量事件名，与前端 `master/src/lib/events.ts` 的常量一致。
const AI_TOKEN_EVENT: &str = "ai:token";

/// 已建立 token 桥的 run 集合：同一 run 只桥接一次，避免每个 token 发两遍。
static SUBSCRIBED_RUNS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 订阅指定 run 的事件，只把文本增量转成 `ai:token` 事件。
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
                return;
            }
        };
        loop {
            match receiver.recv().await {
                Ok(RunEvent { seq, body }) => match body {
                    RunEventBody::TextDelta { text } => {
                        // 载荷形状锁定 `run_id` + `seq` + `text`（前端 `bridge.ts` 的消费方）。
                        let payload =
                            json!({ "run_id": run_id.as_str(), "seq": seq, "text": text });
                        if let Err(error) = app.emit(AI_TOKEN_EVENT, payload) {
                            warn!(run_id = %run_id, error = %error, "发送流式 token 失败");
                        }
                    }
                    // 终态事件到达即收工，省掉一条常驻任务。
                    RunEventBody::Done { .. } | RunEventBody::Error { .. } => return,
                    _ => {}
                },
                Err(RecvError::Lagged(skipped)) => {
                    // 落后只影响流式观感；界面重拉快照即可补齐。
                    warn!(run_id = %run_id, skipped, "AI 事件订阅落后，已跳过部分增量");
                }
                Err(RecvError::Closed) => return,
            }
        }
    });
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
}
