//! AI run 事件落库队列、周期性过期事件清理与事件回放流状态。
//!
//! 为什么从 `run.rs` 拆出来：事件批量写库与周期清理属于独立 IO 后台任务，
//! 与运行时调度逻辑解耦后更便于单独维护与单测。

use std::collections::VecDeque;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use super::{RunEvent, RunEventBody};
use crate::ai::run_store::RunStore;
use crate::ai::time;

/// 事件落库队列容量；写满说明数据库长期不可用或写入严重滞后。
///
/// 数据库只用于「断线补拉」，是增强项：普通流式增量在队列满时丢弃，
/// 终态事件（`Done` / `Error` / 终态 `Status`）使用带超时的阻塞投递保底。
pub(super) const EVENT_PERSIST_QUEUE_CAPACITY: usize = 4_096;

/// 单批落库的最大事件数；批量事务显著降低 SQLite 写入往返。
const EVENT_PERSIST_BATCH_SIZE: usize = 64;

/// 首批事件的最长等待时间；窗口内的连续增量合并进同一事务。
const EVENT_PERSIST_FLUSH_INTERVAL: Duration = Duration::from_millis(40);

/// 终态事件受压时的投递超时上限：避免短暂排队丢掉 `Done` / `Error`，
/// 同时防止数据库彻底卡死时无限阻塞 run 收尾。
pub(super) const TERMINAL_EVENT_SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// 周期性清理过期 `ts_ai_run_events` 的间隔（1 小时）。
///
/// 进程长期运行时不能只靠启动扫描做一次性清理，必须周期性触发 `prune_events`
/// 避免单库事件表无限膨胀。
const EVENT_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 事件落库队列里的一项。
pub(super) enum EventPersistItem {
    /// 一条待落库事件：序号 + 序列化后的正文。
    Event {
        /// 事件序号，与内存环一致。
        seq: u64,
        /// 已序列化的 `RunEventBody` JSON。
        body_json: String,
    },
    /// 冲刷请求：把已入队事件全部写库后回执，供回放补拉与收尾前等待。
    Flush {
        /// 冲刷完成回执。
        ack: oneshot::Sender<()>,
    },
}

/// 把一批事件写进数据库；失败只告警，内存态 run 继续。
async fn flush_event_batch(store: &RunStore, run_id: &str, batch: &mut Vec<(u64, String)>) {
    if batch.is_empty() {
        return;
    }
    let created_at_ms = time::now_ms();
    if let Err(error) = store.append_events(run_id, batch, created_at_ms).await {
        warn!(%run_id, count = batch.len(), %error, "AI run 事件批量落库失败");
    }
    batch.clear();
}

/// 单写者事件落库任务：从队列取事件，按批或按时间窗合并写库。
///
/// 只允许一个任务写同一个 run 的事件表，避免多任务并发 INSERT 抢锁；
/// 句柄释放后发送端关闭，任务写完剩余批次自然退出。
async fn event_persister_loop(
    store: RunStore,
    run_id: String,
    mut rx: mpsc::Receiver<EventPersistItem>,
) {
    let mut batch: Vec<(u64, String)> = Vec::with_capacity(EVENT_PERSIST_BATCH_SIZE);
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let item = if batch.is_empty() {
            match rx.recv().await {
                Some(item) => item,
                None => break,
            }
        } else {
            let at = deadline.expect("批次非空时必有刷新截止时间");
            tokio::select! {
                maybe = rx.recv() => match maybe {
                    Some(item) => item,
                    None => {
                        flush_event_batch(&store, &run_id, &mut batch).await;
                        break;
                    }
                },
                _ = tokio::time::sleep_until(at) => {
                    flush_event_batch(&store, &run_id, &mut batch).await;
                    deadline = None;
                    continue;
                }
            }
        };
        match item {
            EventPersistItem::Event { seq, body_json } => {
                if batch.is_empty() {
                    deadline = Some(tokio::time::Instant::now() + EVENT_PERSIST_FLUSH_INTERVAL);
                }
                batch.push((seq, body_json));
                if batch.len() >= EVENT_PERSIST_BATCH_SIZE {
                    flush_event_batch(&store, &run_id, &mut batch).await;
                    deadline = None;
                }
            }
            EventPersistItem::Flush { ack } => {
                flush_event_batch(&store, &run_id, &mut batch).await;
                deadline = None;
                let _ = ack.send(());
            }
        }
    }
    flush_event_batch(&store, &run_id, &mut batch).await;
}

/// 为绑定数据库的 run 启动单写者落库任务，返回发送端。
///
/// 无 Tokio 运行时（纯同步测试/工具调用）时返回 `None`，事件只留内存。
pub(super) fn spawn_event_persister(
    store: RunStore,
    run_id: &str,
) -> Option<mpsc::Sender<EventPersistItem>> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let (tx, rx) = mpsc::channel(EVENT_PERSIST_QUEUE_CAPACITY);
    runtime.spawn(event_persister_loop(store, run_id.to_owned(), rx));
    Some(tx)
}

/// 启动周期性事件裁剪后台任务；返回一个哨兵发送端，`AiRuntime` 释放后任务立即退出。
pub(super) fn spawn_periodic_event_pruner(store: RunStore) -> Option<watch::Sender<bool>> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let (stop_tx, mut stop_rx) = watch::channel(false);
    runtime.spawn(async move {
        let mut ticker = tokio::time::interval(EVENT_PRUNE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // 首次启动扫描已经跑过一次 prune_events，跳过立刻触发的第 0 拍。
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    match store.prune_events(time::now_ms()).await {
                        Ok(0) => {}
                        Ok(count) => info!(count, "周期清理：过期 AI run 事件已裁剪"),
                        Err(error) => warn!(%error, "周期清理 AI run 事件失败"),
                    }
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
    Some(stop_tx)
}

/// 流式事件消费辅助类型：把历史补拉队列与广播接收器拼成单调递增的事件序列。
pub struct EventStreamState {
    /// 已补发的历史事件。
    pub replay: VecDeque<RunEvent>,
    /// 实时事件接收器。
    pub receiver: broadcast::Receiver<RunEvent>,
    /// 已发送的最大序号。
    pub last_seq: u64,
    /// 是否已看到终态事件。
    pub finished: bool,
}

impl EventStreamState {
    /// 构造流状态。
    pub fn new(replay: Vec<RunEvent>, receiver: broadcast::Receiver<RunEvent>) -> Self {
        let last_seq = replay.last().map(|event| event.seq).unwrap_or(0);
        let finished = replay.iter().any(|event| matches!(event.body, RunEventBody::Done { .. }));
        Self { replay: replay.into(), receiver, last_seq, finished }
    }
}
