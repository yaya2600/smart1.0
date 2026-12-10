//! 单个 AI run 的共享句柄：事件环、取消通知、回放补拉与工具调用幂等落库。
//!
//! 关键可靠性保障：
//! 1. 取消信号使用 `watch::Sender<bool>`，任意数量并发等待者都能可靠唤醒，无丢唤醒窗口；
//! 2. `backfill_after` 在读库前先 `flush_events()`，并校验首部与中间序号连续性，
//!    发现任意空洞都置 `expired = true` 通知前端 `resync`；
//! 3. 终态事件（`Done` / `Error` / 终态 `Status`）使用带超时的异步 `send`，
//!    受压时绝不静默丢弃终态事件；
//! 4. `from_record` 从首条事件推导 `events_min_seq`，不再硬编码 `0`。

use std::collections::BTreeMap;

use serde_json::Value;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot, watch};
use tracing::warn;

use super::event_sink::{EventPersistItem, TERMINAL_EVENT_SEND_TIMEOUT, spawn_event_persister};
use super::{
    AiRunError, EVENT_CHANNEL_CAPACITY, MAX_RUN_EVENTS, RunEvent, RunEventBody, RunSnapshot,
    RunState, ToolClaim, UsageSummary, build_snapshot,
};
use crate::ai::risk;
use crate::ai::run_store::{RunRecord, RunStore, ToolCallClaim, ToolCallRecord, ToolCallStatus};
use crate::ai::state_machine::{RunStatus, transition};
use crate::ai::stop_reason::StopReason;
use crate::ai::time;
use crate::ai::types::ToolCall;

/// 单个 run 的共享句柄。
pub struct RunHandle {
    /// 可变状态。
    pub(super) state: Mutex<RunState>,
    /// 事件广播。
    events: broadcast::Sender<RunEvent>,
    /// 取消信号广播通道：`true` 表示已取消，任意数量等待者均会被可靠唤醒。
    cancel_tx: watch::Sender<bool>,
    /// run 持久化入口；未绑定数据库时为 None，只保留内存行为。
    store: Option<RunStore>,
    /// 事件落库发送端；为 None 时不落库（单测、无库场景）。
    event_tx: Option<mpsc::Sender<EventPersistItem>>,
}

/// 判断事件正文是否属于终态关键事件（受压时必须等待落库而不能静默丢弃）。
fn is_terminal_event(body: &RunEventBody) -> bool {
    match body {
        RunEventBody::Done { .. } | RunEventBody::Error { .. } => true,
        RunEventBody::Status { status } => {
            matches!(status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled)
        }
        _ => false,
    }
}

/// 判断有序事件列表是否存在首部缺口或中间序号空洞。
fn has_sequence_gap(events: &[RunEvent], after: Option<u64>, min_seq: u64) -> bool {
    if let Some(first) = events.first() {
        let expected = after.map_or(0, |cursor| cursor.saturating_add(1));
        if first.seq > expected {
            return true;
        }
        return events.windows(2).any(|pair| pair[1].seq != pair[0].seq.saturating_add(1));
    }
    after.is_none() && min_seq > 0
}

impl RunHandle {
    /// 新建一个运行中句柄并按需挂接单写者事件落库任务。
    pub(super) fn new(state: RunState, store: Option<RunStore>) -> Self {
        let event_tx =
            store.as_ref().and_then(|store| spawn_event_persister(store.clone(), &state.run_id));
        Self::with_event_tx(state, store, event_tx)
    }

    /// 内部构造器，允许单测注入自定义容量的落库队列。
    pub(super) fn with_event_tx(
        state: RunState,
        store: Option<RunStore>,
        event_tx: Option<mpsc::Sender<EventPersistItem>>,
    ) -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (cancel_tx, _) = watch::channel(false);
        Self { state: Mutex::new(state), events, cancel_tx, store, event_tx }
    }

    /// 仅测试使用：构造一个不落库的句柄。
    #[cfg(test)]
    pub(crate) fn for_test(run_id: &str, operator: &str) -> Self {
        Self::new(
            RunState {
                run_id: run_id.to_owned(),
                operator: operator.to_owned(),
                session_id: "session-test".to_owned(),
                instruction: "测试指令".to_owned(),
                provider: "mock".to_owned(),
                model: "mock".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            None,
        )
    }

    /// 只读快照；`after` 为 `None` 时返回全部保留事件。
    pub async fn snapshot(&self, after: Option<u64>) -> RunSnapshot {
        let state = self.state.lock().await;
        build_snapshot(&state, after)
    }

    /// 校验发起者后返回快照。
    ///
    /// # Errors
    ///
    /// 调用者不是本次 run 的发起人时返回 [`AiRunError::Forbidden`]。
    pub async fn snapshot_for(
        &self,
        operator: &str,
        after: Option<u64>,
    ) -> Result<RunSnapshot, AiRunError> {
        let state = self.state.lock().await;
        if state.operator != operator {
            return Err(AiRunError::Forbidden);
        }
        Ok(build_snapshot(&state, after))
    }

    /// 按游标补拉事件，并判断是否存在首部或中间序号空洞。
    ///
    /// 当客户端游标落在内存水位之前或内存事件无法无缝衔接时，先冲刷在途落库队列再读 SQLite，
    /// 避免内存已淘汰但数据库尚未落盘造成虚假空洞；若合并后仍有首部或中间序号缺口，
    /// 返回 `expired = true` 通知前端触发 `resync`。
    ///
    /// # Errors
    ///
    /// 调用者不是本次 run 的发起人时返回 [`AiRunError::Forbidden`]。
    pub async fn backfill_after(
        &self,
        operator: &str,
        after: Option<u64>,
    ) -> Result<(RunSnapshot, Vec<RunEvent>, bool), AiRunError> {
        let (snapshot, memory, min_seq, next_seq, run_id, store) = {
            let state = self.state.lock().await;
            if state.operator != operator {
                return Err(AiRunError::Forbidden);
            }
            let memory: Vec<RunEvent> = state
                .events
                .iter()
                .filter(|event| after.is_none_or(|seq| event.seq > seq))
                .cloned()
                .collect();
            (
                build_snapshot(&state, None),
                memory,
                state.events_min_seq,
                state.next_seq,
                state.run_id.clone(),
                self.store.clone(),
            )
        };

        let mut merged: BTreeMap<u64, RunEvent> =
            memory.into_iter().map(|event| (event.seq, event)).collect();
        let mut expired = false;
        let needs_store = match after {
            Some(seq) => {
                // 若游标已经追平最新事件（seq + 1 >= next_seq 且未落到淘汰水位之前），
                // 无需冲刷队列或查询 SQLite，直接返回空增量。
                let caught_up = seq >= min_seq && seq.saturating_add(1) >= next_seq;
                if caught_up {
                    false
                } else {
                    seq < min_seq
                        || merged.keys().next().is_none_or(|first| *first > seq.saturating_add(1))
                }
            }
            None => min_seq > 0,
        };
        if needs_store {
            // 读库前先冲刷内存落库队列，消除「刚淘汰出内存环、但还在 40ms 批量窗口里未写盘」的空洞。
            self.flush_events().await;
            match store.as_ref() {
                Some(store) => match store.load_events(&run_id, after).await {
                    Ok(records) => {
                        for record in records {
                            match serde_json::from_str::<RunEventBody>(&record.body_json) {
                                Ok(body) => {
                                    merged
                                        .entry(record.seq)
                                        .or_insert(RunEvent { seq: record.seq, body });
                                }
                                Err(error) => {
                                    warn!(%run_id, seq = record.seq, %error, "补拉事件 JSON 损坏，跳过");
                                }
                            }
                        }
                    }
                    Err(error) => {
                        warn!(%run_id, %error, "补拉 AI run 事件失败，将发送 resync");
                        expired = true;
                    }
                },
                None => expired = true,
            }
        }

        let events: Vec<RunEvent> = merged.into_values().collect();
        if has_sequence_gap(&events, after, min_seq) {
            expired = true;
        }
        Ok((snapshot, events, expired))
    }

    /// 校验发起者后订阅事件。
    ///
    /// # Errors
    ///
    /// 调用者不是本次 run 的发起人时返回 [`AiRunError::Forbidden`]。
    pub async fn subscribe_for(
        &self,
        operator: &str,
    ) -> Result<broadcast::Receiver<RunEvent>, AiRunError> {
        let state = self.state.lock().await;
        if state.operator != operator {
            return Err(AiRunError::Forbidden);
        }
        Ok(self.events.subscribe())
    }

    /// 当前状态。
    pub async fn status(&self) -> RunStatus {
        self.state.lock().await.status
    }

    /// 订阅事件。
    pub fn subscribe(&self) -> broadcast::Receiver<RunEvent> {
        self.events.subscribe()
    }

    /// 是否已请求取消。
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_tx.borrow()
    }

    /// 等待取消通知；已经取消时立即返回，支持任意数量并发等待者且绝不丢唤醒。
    pub async fn cancelled(&self) {
        let mut rx = self.cancel_tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    /// 请求取消，广播唤醒所有正在或即将等待取消的调用方。
    pub fn cancel(&self) {
        // 必须用 send_replace：尚无订阅者时 send() 会返回 Err 且不更新值，
        // 导致后续才调用 cancelled() / is_cancelled() 的调用方读到旧值 false。
        self.cancel_tx.send_replace(true);
    }

    /// 推送一条文本增量。
    pub async fn emit_text(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.emit(RunEventBody::TextDelta { text: text.to_owned() }).await;
    }

    /// 推送一条推理增量。
    pub async fn emit_reasoning(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.emit(RunEventBody::ReasoningDelta { text: text.to_owned() }).await;
    }

    /// 推送工具调用。
    pub async fn emit_tool_call(&self, call_id: &str, name: &str, input: &Value) {
        self.emit(RunEventBody::ToolCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            input: input.clone(),
        })
        .await;
    }

    /// 推送工具结果。
    pub async fn emit_tool_result(&self, call_id: &str, name: &str, ok: bool, content: Value) {
        self.emit(RunEventBody::ToolResult {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            ok,
            content,
        })
        .await;
    }

    /// 追加并广播一条事件，并投递到单写者落库队列。
    ///
    /// 普通流式事件采用非阻塞 `try_send` 避免拖慢生成；终态事件（`Done` / `Error` /
    /// 终态 `Status`）采用带超时 `send`，确保高背压下终态事件不被静默丢弃。
    pub(super) async fn emit(&self, body: RunEventBody) {
        let terminal = is_terminal_event(&body);
        let (event, run_id) = {
            let mut state = self.state.lock().await;
            let seq = state.next_seq;
            state.next_seq = state.next_seq.saturating_add(1);
            state.updated_at_ms = time::now_ms();
            let event = RunEvent { seq, body };
            state.events.push(event.clone());
            if state.events.len() > MAX_RUN_EVENTS {
                let excess = state.events.len() - MAX_RUN_EVENTS;
                state.events.drain(0..excess);
                if let Some(first) = state.events.first() {
                    state.events_min_seq = first.seq;
                }
            }
            (event, state.run_id.clone())
        };
        let _ = self.events.send(event.clone());
        if let Some(tx) = self.event_tx.as_ref() {
            match serde_json::to_string(&event.body) {
                Ok(body_json) => {
                    let item = EventPersistItem::Event { seq: event.seq, body_json };
                    if terminal {
                        match tokio::time::timeout(TERMINAL_EVENT_SEND_TIMEOUT, tx.send(item)).await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {}
                            Err(_) => {
                                warn!(
                                    %run_id,
                                    seq = event.seq,
                                    timeout_ms = TERMINAL_EVENT_SEND_TIMEOUT.as_millis() as u64,
                                    "AI run 终态事件落库排队超时，放弃落库"
                                );
                            }
                        }
                    } else {
                        match tx.try_send(item) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                warn!(%run_id, seq = event.seq, "AI run 事件落库队列已满，丢弃该事件");
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {}
                        }
                    }
                }
                Err(error) => warn!(%run_id, %error, "AI run 事件序列化失败，跳过落库"),
            }
        }
    }

    /// 等待已入队事件全部落库；无落库发送端时直接返回。
    pub(super) async fn flush_events(&self) {
        let Some(tx) = self.event_tx.as_ref() else {
            return;
        };
        let (ack, wait) = oneshot::channel();
        if tx.send(EventPersistItem::Flush { ack }).await.is_err() {
            return;
        }
        let _ = wait.await;
    }

    /// 把内存状态整理成一条可落库的记录。
    pub(super) fn to_record(&self, state: &RunState) -> RunRecord {
        RunRecord {
            run_id: state.run_id.clone(),
            operator: state.operator.clone(),
            session_id: state.session_id.clone(),
            instruction: state.instruction.clone(),
            provider: state.provider.clone(),
            model: state.model.clone(),
            status: state.status,
            output: state.output.clone(),
            error: state.error.clone(),
            stop_reason: state.stop_reason.map(|reason| reason.as_str().to_owned()),
            created_at_ms: state.created_at_ms,
            updated_at_ms: state.updated_at_ms,
            heartbeat_at_ms: time::now_ms(),
        }
    }

    /// 工具调用占位：写操作执行前先落一行，崩溃后据此判定结果未知。
    pub async fn claim_tool_call(&self, operator: &str, call: &ToolCall) -> ToolClaim {
        let Some(store) = self.store.as_ref() else {
            return ToolClaim::Fresh;
        };
        let run_id = self.state.lock().await.run_id.clone();
        let record = ToolCallRecord {
            run_id: run_id.clone(),
            call_id: call.id.clone(),
            operator: operator.to_owned(),
            tool: call.name.clone(),
            args_hash: risk::params_hash(&call.input),
            status: ToolCallStatus::Pending,
            result_json: None,
            error_json: None,
            started_at_ms: time::now_ms(),
            finished_at_ms: None,
        };
        match store.claim_tool_call(&record).await {
            Ok(ToolCallClaim::Fresh) => {
                if let Err(error) = store.mark_tool_call_running(&run_id, &call.id).await {
                    warn!(%error, %run_id, call_id = %call.id, "工具调用状态推进失败");
                }
                ToolClaim::Fresh
            }
            Ok(ToolCallClaim::Completed(record)) => {
                let Some(payload) = record.result_json.as_deref() else {
                    warn!(%run_id, call_id = %call.id, "已完成调用缺少结果，跳过本次调用");
                    return ToolClaim::Unresolved {
                        call_id: call.id.clone(),
                        tool: call.name.clone(),
                        status: record.status,
                    };
                };
                match serde_json::from_str::<Value>(payload) {
                    Ok(value) => {
                        let content = value.get("content").cloned().unwrap_or(Value::Null);
                        let model_text = value
                            .get("model_text")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| content.to_string());
                        ToolClaim::Reuse { content, model_text }
                    }
                    Err(error) => {
                        warn!(%error, %run_id, call_id = %call.id, "缓存结果无法解析，跳过本次调用");
                        ToolClaim::Unresolved {
                            call_id: call.id.clone(),
                            tool: call.name.clone(),
                            status: record.status,
                        }
                    }
                }
            }
            Ok(ToolCallClaim::Unresolved(record)) => {
                warn!(
                    %run_id,
                    call_id = %call.id,
                    status = record.status.as_str(),
                    "工具调用状态未知或参数冲突，跳过本次调用"
                );
                ToolClaim::Unresolved {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    status: record.status,
                }
            }
            Err(error) => {
                warn!(%error, %run_id, call_id = %call.id, "工具调用占位失败，按首次执行继续");
                ToolClaim::Fresh
            }
        }
    }

    /// 回填工具调用结果；未绑定数据库时什么都不做。
    pub async fn finish_tool_call(&self, call_id: &str, ok: bool, payload: &Value) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let run_id = self.state.lock().await.run_id.clone();
        if let Err(error) =
            store.finish_tool_call(&run_id, call_id, ok, &payload.to_string(), time::now_ms()).await
        {
            warn!(%error, %run_id, call_id, "工具调用结果落库失败");
        }
    }

    /// 落库；未绑定数据库或写入失败都只记日志，不打断 run。
    pub(super) async fn save_record(&self, record: RunRecord) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if let Err(error) = store.save_run(&record).await {
            warn!(run_id = %record.run_id, %error, "AI run 落库失败");
        }
    }

    /// 没有后台循环代为收尾时，直接把 run 落到终态。
    pub(super) async fn finish_without_loop(&self, status: RunStatus, stop_reason: StopReason) {
        let (record, applied) = {
            let mut state = self.state.lock().await;
            state.stop_reason = Some(stop_reason);
            state.status = match transition(state.status, status) {
                Ok(next) => next,
                Err(error) => {
                    warn!(run_id = %state.run_id, %error, "无后台循环收尾时状态跃迁被拒绝");
                    state.status
                }
            };
            state.updated_at_ms = time::now_ms();
            (self.to_record(&state), state.status)
        };
        self.save_record(record).await;
        self.emit(RunEventBody::Status { status: applied }).await;
        self.flush_events().await;
    }

    /// 用数据库记录重建句柄；从首条已加载事件推导 `events_min_seq`，
    /// 避免早期事件已被数据库按上限裁剪后仍硬编码 `0` 掩盖空洞。
    pub(super) fn from_record(
        record: RunRecord,
        events: Vec<RunEvent>,
        store: Option<RunStore>,
    ) -> Self {
        let events_min_seq = events.first().map_or(0, |event| event.seq);
        let next_seq = events.last().map_or(0, |event| event.seq.saturating_add(1));
        Self::new(
            RunState {
                run_id: record.run_id,
                operator: record.operator,
                session_id: record.session_id,
                instruction: record.instruction,
                provider: record.provider,
                model: record.model,
                status: record.status,
                created_at_ms: record.created_at_ms,
                updated_at_ms: record.updated_at_ms,
                output: record.output,
                error: record.error,
                stop_reason: record.stop_reason.as_deref().and_then(StopReason::parse),
                usage: UsageSummary::default(),
                events,
                events_min_seq,
                next_seq,
            },
            store,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    /// 多个并发等待者在 cancel() 触发时必须全部被唤醒，不得只唤醒其中一个。
    #[tokio::test]
    async fn cancel_wakes_multiple_concurrent_waiters() {
        let handle = Arc::new(RunHandle::for_test("run-multi-cancel", "alice"));
        let mut tasks = Vec::new();
        for _ in 0..4 {
            let h = Arc::clone(&handle);
            tasks.push(tokio::spawn(async move {
                h.cancelled().await;
            }));
        }
        tokio::task::yield_now().await;
        handle.cancel();
        for task in tasks {
            tokio::time::timeout(Duration::from_millis(200), task)
                .await
                .expect("每个等待者都必须在取消后立即唤醒")
                .expect("等待任务不应 panic");
        }
    }

    /// `from_record` 必须从首条事件的序号推导 `events_min_seq`，反映已被裁剪的早期事件。
    #[tokio::test]
    async fn from_record_derives_events_min_seq_from_first_event() {
        let record = RunRecord {
            run_id: "run-pruned".to_owned(),
            operator: "alice".to_owned(),
            session_id: "s1".to_owned(),
            instruction: "hi".to_owned(),
            provider: "p".to_owned(),
            model: "m".to_owned(),
            status: RunStatus::Completed,
            output: "ok".to_owned(),
            error: None,
            stop_reason: Some("completed".to_owned()),
            created_at_ms: 1,
            updated_at_ms: 2,
            heartbeat_at_ms: 2,
        };
        let events = vec![
            RunEvent { seq: 50, body: RunEventBody::TextDelta { text: "a".to_owned() } },
            RunEvent { seq: 51, body: RunEventBody::TextDelta { text: "b".to_owned() } },
        ];
        let handle = RunHandle::from_record(record, events, None);
        let snapshot = handle.snapshot(None).await;
        assert_eq!(snapshot.events_min_seq, 50, "首条事件序号为 50 时水位必须是 50 而非 0");

        let (_, _, expired) = handle.backfill_after("alice", None).await.expect("归属合法");
        assert!(expired, "从头回放但早期事件 0..50 已裁剪，必须触发 resync");
    }

    /// 回放事件中间出现序号断层（如 0, 1, 3）时，`has_sequence_gap` 必须检出空洞。
    #[test]
    fn sequence_gap_detects_interior_hole() {
        let contiguous = vec![
            RunEvent { seq: 0, body: RunEventBody::TextDelta { text: "a".to_owned() } },
            RunEvent { seq: 1, body: RunEventBody::TextDelta { text: "b".to_owned() } },
        ];
        assert!(!has_sequence_gap(&contiguous, None, 0));

        let with_hole = vec![
            RunEvent { seq: 0, body: RunEventBody::TextDelta { text: "a".to_owned() } },
            RunEvent { seq: 2, body: RunEventBody::TextDelta { text: "c".to_owned() } },
        ];
        assert!(has_sequence_gap(&with_hole, None, 0), "中间缺失 seq=1 必须判定存在空洞");
    }

    /// 落库队列满时，终态 `Done` 事件必须等待槽位释放入队，而不是像普通增量一样直接丢弃。
    #[tokio::test]
    async fn terminal_done_event_waits_for_backpressure_instead_of_dropping() {
        let (tx, mut rx) = mpsc::channel(1);
        // 先占满唯一槽位。
        tx.try_send(EventPersistItem::Event { seq: 999, body_json: "{}".to_owned() })
            .expect("测试预填槽位应成功");

        let handle = Arc::new(RunHandle::with_event_tx(
            RunState {
                run_id: "run-bp".to_owned(),
                operator: "alice".to_owned(),
                session_id: "s-bp".to_owned(),
                instruction: "hi".to_owned(),
                provider: "p".to_owned(),
                model: "m".to_owned(),
                status: RunStatus::Running,
                created_at_ms: 0,
                updated_at_ms: 0,
                output: String::new(),
                error: None,
                stop_reason: None,
                usage: UsageSummary::default(),
                events: Vec::new(),
                events_min_seq: 0,
                next_seq: 0,
            },
            None,
            Some(tx),
        ));

        let emitter = tokio::spawn({
            let handle = Arc::clone(&handle);
            async move {
                handle
                    .emit(RunEventBody::Done {
                        status: RunStatus::Completed,
                        output: "ok".to_owned(),
                        stop_reason: Some(StopReason::Completed),
                        usage: UsageSummary::default(),
                    })
                    .await;
            }
        });

        // 稍微延迟后消费掉占位的旧项，让终态 Done 顺利入队。
        tokio::time::sleep(Duration::from_millis(20)).await;
        let first = rx.recv().await.expect("应取出占位项");
        assert!(matches!(first, EventPersistItem::Event { seq: 999, .. }));
        emitter.await.expect("emit 任务不应 panic");

        let persisted = rx.recv().await.expect("Done 终态事件不得在背压下丢失");
        assert!(matches!(persisted, EventPersistItem::Event { seq: 0, .. }));
    }

    /// 客户端游标已追平最新事件时，即使没有绑定数据库也应直接返回空增量且不误报 `expired`。
    #[tokio::test]
    async fn backfill_after_at_latest_cursor_returns_empty_without_false_expired() {
        let handle = RunHandle::for_test("run-caught-up", "alice");
        handle.emit_text("hello").await;
        handle.emit_text("world").await;

        let (_, events, expired) =
            handle.backfill_after("alice", Some(1)).await.expect("归属校验应通过");
        assert!(events.is_empty(), "游标已到末尾，不应返回重复事件");
        assert!(!expired, "游标已追平，绝不能误判成需要 resync");
    }
}
