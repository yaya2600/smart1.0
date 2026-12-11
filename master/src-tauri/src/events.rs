//! 事件桥：把进程内操作员事件总线 `core.bus` 转发成 Tauri 前端事件 `agent:event`。
//!
//! v2 没有 WebSocket / SSE，前端只靠 `app.emit` 收推送；事件名必须与
//! `master/src/lib/events.ts` 里的 `AGENT_EVENT` 完全一致。
//!
//! 导出形状的分工：
//! - `AgentResponse`（agent 任务回执）拍平成前端已认识的字段名：文件上传 /
//!   下载与目录列表都在等 `task_id` + `response_type` 的回执，判定逻辑见
//!   `master/src/lib/fileTransfer.ts` 的 `extractEventEntries`；
//! - 其余消息保留 Havoc 线格式信封 `{ Head, Body }`，前端遇到不认识的结构
//!   会返回空数组而不是抛错，因此不会打断等待中的传输。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use red_cell_common::operator::OperatorMessage;
use serde_json::{Value, json};
use smartlink_app::Core;
use smartlink_core::remote::RemoteSessionInfo;
use tauri::Emitter;
use tracing::warn;

use crate::commands::remote_session::RemoteSessionView;

/// 前端会话事件名；必须与 `master/src/lib/events.ts` 的 `AGENT_EVENT` 一致。
const AGENT_EVENT: &str = "agent:event";

/// 远程会话快照事件名；必须与 `master/src/lib/events.ts` 的 `REMOTE_SESSIONS_EVENT` 一致。
const REMOTE_SESSIONS_EVENT: &str = "remote:sessions";

/// 运行日志文件更新事件名；必须与 `master/src/lib/events.ts` 的 `LOG_UPDATED_EVENT` 一致。
const LOG_UPDATED_EVENT: &str = "log:updated";

/// 日志写入事件合并防抖窗口（毫秒）：高频落盘时合并推送，避免刷爆 WebView。
const LOG_NOTIFY_COALESCE_MS: u64 = 250;

/// 后台被动掉线与终态回收的对账周期（秒）；仅在存在远程会话时才运行，空闲零开销。
const REMOTE_RECONCILE_INTERVAL_SECS: u64 = 5;

/// 平铺回执的 `type` 标签，供前端日志与排查区分事件种类。
const AGENT_RESPONSE_TYPE: &str = "AgentResponse";

/// 回执类型键：`INFO` / `GOOD` / `ERROR` / `EXIT` 等，写入点见
/// `core/src/dispatch/response.rs` 的 `agent_response_extra`。
const EXTRA_TYPE_KEY: &str = "Type";

/// 回执状态文本键，与 [`EXTRA_TYPE_KEY`] 同一写入点。
const EXTRA_MESSAGE_KEY: &str = "Message";

/// 文件传输任务 id 键，与 [`EXTRA_TYPE_KEY`] 同一写入点；没有任务 id 的回执
/// 与传输无关，前端会自行忽略。
const EXTRA_TASK_ID_KEY: &str = "TaskID";

/// 从 `extra` 取字符串字段；缺失或类型不是字符串时返回空串。
///
/// 前端 `normalizeTransferEntry` 只在字段确实是字符串时才采用，
/// 这里统一归一成空串，省掉前端第二次类型判断。
fn extra_string(extra: &BTreeMap<String, Value>, key: &str) -> String {
    extra.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// 把一条操作员消息整理成前端事件载荷。
///
/// `AgentResponse` 拍平；其余消息原样序列化成 Havoc 信封。
pub(crate) fn bus_event_payload(message: &OperatorMessage) -> Value {
    if let OperatorMessage::AgentResponse(message) = message {
        // 先拍平前端等回执要用的四个字段；`task_id` / `response_type` 等
        // 小写键是判定入口，后续合并协议字段时不能被覆盖。
        let mut payload = json!({
            "type": AGENT_RESPONSE_TYPE,
            "task_id": extra_string(&message.info.extra, EXTRA_TASK_ID_KEY),
            "response_type": extra_string(&message.info.extra, EXTRA_TYPE_KEY),
            "message": extra_string(&message.info.extra, EXTRA_MESSAGE_KEY),
            "output": &message.info.output,
            "demon_id": &message.info.demon_id,
            "command_id": &message.info.command_id,
        });

        // 文件传输的进度与完成字段（`FileName` / `CurrentSize` /
        // `ExpectedSize` / `SizeBytes` / `FileID` / `MiscType` / `State`）
        // 全部装在 `message.info.extra` 里，上面那次拍平没有带上它们。
        // 这里把 extra 的顶层键原样并入载荷；同名键保留已拍平的小写值，
        // 避免协议字段把 `task_id` 这类判定入口改写成别的形状。
        if let Value::Object(map) = &mut payload {
            for (key, value) in &message.info.extra {
                map.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        return payload;
    }
    serde_json::to_value(message).unwrap_or_else(|error| {
        // 序列化失败只可能是协议类型自身的实现有缺陷；丢弃这一条事件，
        // 但不能让整条事件桥跟着退出。
        warn!(error = %error, "操作员事件序列化失败，本条事件已丢弃");
        Value::Null
    })
}

/// 把核心快照转成前端 `RemoteSessionInfo` 同构视图列表。
pub(crate) fn remote_session_views(sessions: &[RemoteSessionInfo]) -> Vec<RemoteSessionView> {
    sessions
        .iter()
        .map(|info| RemoteSessionView {
            session_id: info.id.get(),
            protocol: info.protocol.as_str().to_owned(),
            host: info.host.clone(),
            port: info.port,
            title: info.title.clone(),
            state: info.state.as_str().to_owned(),
            started_at_ms: info.started_at_ms,
        })
        .collect()
}

/// 启动事件桥后台任务：持续订阅 `core.bus`（`agent:event`）与 `core.remote`（`remote:sessions`）并逐条 `emit` 到前端。
pub(crate) fn spawn_event_bridge<R: tauri::Runtime>(app: tauri::AppHandle<R>, core: Arc<Core>) {
    let mut receiver = core.bus.subscribe();
    let app_for_bus = app.clone();
    let core_for_bus = Arc::clone(&core);
    tauri::async_runtime::spawn(async move {
        loop {
            match receiver.recv().await {
                Some(message) => {
                    let payload = bus_event_payload(&message);
                    if let Err(error) = app_for_bus.emit(AGENT_EVENT, payload) {
                        // 窗口尚未创建或已销毁都会走到这里；桥本身继续工作，
                        // 下一个窗口起来后自然恢复接收。
                        warn!(error = %error, "发送 agent:event 失败");
                    }
                }
                None => {
                    // `EventReceiver::recv` 在广播关闭或订阅落后时都返回 None，
                    // 并丢弃内部订阅。本任务持有 Arc<Core>，总线不会先关闭，
                    // 因此这里必然是订阅落后：重新订阅，避免一次突发把界面
                    // 更新永久打断。
                    warn!("操作员事件订阅落后，已重新订阅");
                    receiver = core_for_bus.bus.subscribe();
                }
            }
        }
    });

    spawn_remote_sessions_bridge(app.clone(), core);
    spawn_log_update_bridge(app);
}

/// 运行日志写入事件桥：订阅 `SizeRollingWriter` 的落盘广播，按 250ms 合并后推送 `log:updated`。
fn spawn_log_update_bridge<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    let mut rx = smartlink_core::logging::subscribe_log_notifications();
    tauri::async_runtime::spawn(async move {
        loop {
            let first = match rx.recv().await {
                Ok(note) => note,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    // 高频写日志导致丢帧：直接发一条通用滚动刷新信号让日志页自同步。
                    let _ = app.emit(LOG_UPDATED_EVENT, json!({ "fileName": "", "rolled": true }));
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };

            let mut latest_file = first.file_name;
            let mut rolled = first.rolled;
            // 在短窗口内合并后续日志写入，既保持实时性又避免每条 tracing 都发一次 IPC。
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(LOG_NOTIFY_COALESCE_MS);
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match tokio::time::timeout(remaining, rx.recv()).await {
                    Ok(Ok(next)) => {
                        latest_file = next.file_name;
                        rolled |= next.rolled;
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                        rolled = true;
                        break;
                    }
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                    Err(_) => break,
                }
            }

            let _ =
                app.emit(LOG_UPDATED_EVENT, json!({ "fileName": latest_file, "rolled": rolled }));
        }
    });
}

/// 远程会话快照推送桥：状态表变更即刻推送，兼顾每 5 秒对账被动掉线与终态回收（无变化不发）。
fn spawn_remote_sessions_bridge<R: tauri::Runtime>(app: tauri::AppHandle<R>, core: Arc<Core>) {
    let mut changes = core.remote.subscribe_changes();
    tauri::async_runtime::spawn(async move {
        let mut reconcile_tick =
            tokio::time::interval(Duration::from_secs(REMOTE_RECONCILE_INTERVAL_SECS));
        // 首拍已在挂载时由前端主动拉取，这里跳过启动瞬间的空 tick。
        reconcile_tick.tick().await;
        let mut last_emitted: Option<Vec<RemoteSessionInfo>> = None;

        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                _ = reconcile_tick.tick() => {
                    // 空闲无会话时不刷表、不发事件。
                    if core.remote.count() == 0 && last_emitted.as_ref().is_none_or(Vec::is_empty) {
                        continue;
                    }
                }
            }

            let snapshot = core.remote_session_snapshot();
            // 仅当快照真实变化时才推送，避免对账空转或合并变更引起前端无效重渲染。
            if last_emitted.as_ref() == Some(&snapshot) {
                continue;
            }
            let views = remote_session_views(&snapshot);
            last_emitted = Some(snapshot);
            if let Err(error) = app.emit(REMOTE_SESSIONS_EVENT, &views) {
                warn!(error = %error, "发送 remote:sessions 失败");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::operator::{
        AgentResponseInfo, AgentUpdateInfo, EventCode, Message, MessageHead,
    };

    /// 构造一条固定头部的测试消息。
    fn head(event: EventCode) -> MessageHead {
        MessageHead {
            event,
            user: "teamserver".to_owned(),
            timestamp: "0".to_owned(),
            one_time: String::new(),
        }
    }

    /// 带任务 id 的回执必须拍平成文件传输等待的四个字段。
    #[test]
    fn agent_response_is_flattened_for_file_transfer() {
        let mut extra = BTreeMap::new();
        extra.insert("TaskID".to_owned(), json!("T-1"));
        extra.insert("Type".to_owned(), json!("INFO"));
        extra.insert("Message".to_owned(), json!("传输中"));
        // 下载进度 / 完成的协议字段：前端按这几个名字读进度与文件名。
        extra.insert("MiscType".to_owned(), json!("download-progress"));
        extra.insert("FileID".to_owned(), json!("9"));
        extra.insert("FileName".to_owned(), json!("hostname"));
        extra.insert("CurrentSize".to_owned(), json!("4"));
        extra.insert("ExpectedSize".to_owned(), json!("7"));
        let message = OperatorMessage::AgentResponse(Message {
            head: head(EventCode::Session),
            info: AgentResponseInfo {
                demon_id: "00000001".to_owned(),
                command_id: "7".to_owned(),
                output: "aGVsbG8=".to_owned(),
                command_line: None,
                extra,
            },
        });

        let payload = bus_event_payload(&message);

        assert_eq!(payload["type"], json!("AgentResponse"));
        assert_eq!(payload["task_id"], json!("T-1"));
        assert_eq!(payload["response_type"], json!("INFO"));
        assert_eq!(payload["message"], json!("传输中"));
        assert_eq!(payload["output"], json!("aGVsbG8="));
        // `extra` 的顶层键必须出现在载荷顶层，前端 progress 归一化只看这一层。
        assert_eq!(payload["MiscType"], json!("download-progress"));
        assert_eq!(payload["FileID"], json!("9"));
        assert_eq!(payload["FileName"], json!("hostname"));
        assert_eq!(payload["CurrentSize"], json!("4"));
        assert_eq!(payload["ExpectedSize"], json!("7"));
    }

    /// 缺失的扩展字段归一成空串，前端按「无任务 id」忽略即可。
    #[test]
    fn missing_extra_fields_become_empty_strings() {
        let message = OperatorMessage::AgentResponse(Message {
            head: head(EventCode::Session),
            info: AgentResponseInfo {
                demon_id: "00000002".to_owned(),
                command_id: "8".to_owned(),
                output: String::new(),
                command_line: None,
                extra: BTreeMap::new(),
            },
        });

        let payload = bus_event_payload(&message);

        assert_eq!(payload["task_id"], json!(""));
        assert_eq!(payload["response_type"], json!(""));
        assert_eq!(payload["message"], json!(""));
    }

    /// 非回执消息保留 Havoc 信封，前端拆不出条目不报错。
    #[test]
    fn other_messages_keep_havoc_envelope() {
        let message = OperatorMessage::AgentUpdate(Message {
            head: head(EventCode::Session),
            info: AgentUpdateInfo { agent_id: "00000001".to_owned(), marked: "Dead".to_owned() },
        });

        let payload = bus_event_payload(&message);

        assert_eq!(payload["Head"]["Event"], json!(0x7));
        assert_eq!(payload["Body"]["SubEvent"], json!(0x5));
        assert_eq!(payload["Body"]["Info"]["Marked"], json!("Dead"));
    }

    /// `remote_session_views` 必须产出与前端 `RemoteSessionInfo` 严格一致的 camelCase 字段。
    #[test]
    fn remote_session_views_serialize_camel_case_contract() {
        use smartlink_core::remote::{RemoteProtocol, RemoteSessionId, SessionState};

        let views = remote_session_views(&[RemoteSessionInfo {
            id: RemoteSessionId(7),
            protocol: RemoteProtocol::Ssh,
            host: "10.0.0.9".to_owned(),
            port: 22,
            title: "prod".to_owned(),
            state: SessionState::Ready,
            started_at_ms: 1_700_000_000_000,
        }]);
        let value = serde_json::to_value(&views).expect("serialize views");
        assert_eq!(value[0]["sessionId"], json!(7));
        assert_eq!(value[0]["protocol"], json!("ssh"));
        assert_eq!(value[0]["state"], json!("ready"));
        assert_eq!(value[0]["startedAtMs"], json!(1_700_000_000_000u64));
    }
}
