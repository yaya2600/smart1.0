//! 屏幕帧独立通道（S8）：2590 回调 -> 容量 2 的广播队列 -> 订阅者。
//!
//! 为什么绕开 EventBus：EventBus 是容量 256 的通用广播，满了会随机丢事件；
//! 屏幕流需要「只保留最新、满了丢最旧」的背压语义，而且二进制帧不应该被
//! base64 塞进 JSON（体积 +33%）。设计细节见
//! `docs/SCREEN-STREAM-PROTOCOL.md` §1.1 与 §4。
//!
//! 一个 teamserver 进程只应有一个全局通道（[`ScreenFrameHub::global`]），
//! 因为 agent 回调处理器与运维端 WebSocket 端点必须看到同一份队列。
//! 测试可以调用 [`ScreenFrameHub::new`] 建独立实例，互不影响。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use red_cell_common::demon::{ScreenFrame, ScreenFrameReassembler, ScreenReassemblyOutcome};
use tokio::sync::broadcast;
use tracing::{debug, info};

/// 每个订阅者最多积压的帧数。
///
/// 取 2 的理由：允许「正在发送的一帧 + 排队一帧」，轻微抖动不丢帧；
/// 再大就会攒延迟（10 帧约 333 ms），实时桌面宁可丢帧也不要延迟。
pub const SCREEN_FRAME_CHANNEL_CAPACITY: usize = 2;

/// 统计日志的最小间隔（秒）。
///
/// 每帧都打日志会把磁盘写满，5 秒一次足够复盘吞吐与丢帧趋势。
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 单个 agent 的屏幕通道累计计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenStreamStats {
    /// 收到的 2590 回调帧数（含分片）。
    pub received_frames: u64,
    /// 成功投递给至少一个订阅者的完整帧数。
    pub published_frames: u64,
    /// 因为没有订阅者而直接丢弃的完整帧数（T4.3）。
    pub dropped_no_subscriber: u64,
    /// 订阅者消费太慢、被广播环覆盖的帧数（T4.2）。
    pub dropped_lagged: u64,
    /// 帧头解析失败或分片重组失败的次数。
    pub malformed_frames: u64,
}

/// 单个 agent 的通道状态。
#[derive(Debug)]
struct AgentChannel {
    /// 广播发送端；容量固定为 [`SCREEN_FRAME_CHANNEL_CAPACITY`]。
    sender: broadcast::Sender<Arc<ScreenFrame>>,
    /// 分片重组器，只服务这一个 agent。
    reassembler: ScreenFrameReassembler,
    /// 累计收到的帧数。
    received_frames: u64,
    /// 累计投递成功的完整帧数。
    published_frames: u64,
    /// 累计因无订阅者丢弃的帧数。
    dropped_no_subscriber: u64,
    /// 订阅者侧记录的滞后丢帧数，写入这里供统计读取。
    dropped_lagged: Arc<AtomicU64>,
    /// 累计解析/重组失败次数。
    malformed_frames: u64,
    /// 上一次打印统计日志的时刻。
    last_log_at: Instant,
    /// 上一次打印统计日志时的 `published_frames`，用来算瞬时 fps。
    last_log_published: u64,
}

impl AgentChannel {
    /// 新建一个空通道。
    fn new() -> Self {
        let (sender, _receiver) = broadcast::channel(SCREEN_FRAME_CHANNEL_CAPACITY);
        Self {
            sender,
            reassembler: ScreenFrameReassembler::new(),
            received_frames: 0,
            published_frames: 0,
            dropped_no_subscriber: 0,
            dropped_lagged: Arc::new(AtomicU64::new(0)),
            malformed_frames: 0,
            last_log_at: Instant::now(),
            last_log_published: 0,
        }
    }

    /// 把完整帧投递给所有订阅者。
    ///
    /// 广播环满时由 tokio 自动覆盖最旧的帧，订阅者下次读取会先收到
    /// `Lagged`，再由订阅端把跳过的帧数记到 `dropped_lagged`。
    fn publish(&mut self, frame: ScreenFrame) {
        // `receiver_count()` 为 0 时 `send` 必然返回 `Err`，这里提前计数，
        // 避免无人观看时每帧都构造一次 `Arc` 并走一次错误分支。
        if self.sender.receiver_count() == 0 {
            self.dropped_no_subscriber += 1;
            return;
        }
        match self.sender.send(Arc::new(frame)) {
            Ok(_) => self.published_frames += 1,
            Err(_) => self.dropped_no_subscriber += 1,
        }
    }

    /// 每 [`STATS_LOG_INTERVAL`] 打印一次汇总，避免逐帧刷日志。
    fn maybe_log_stats(&mut self, agent_id: u32) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_log_at);
        if elapsed < STATS_LOG_INTERVAL {
            return;
        }
        let published_delta = self.published_frames.saturating_sub(self.last_log_published);
        let fps = published_delta as f64 / elapsed.as_secs_f64();
        info!(
            %agent_id,
            sent = self.published_frames,
            dropped_no_subscriber = self.dropped_no_subscriber,
            dropped_lagged = self.dropped_lagged.load(Ordering::Relaxed),
            malformed = self.malformed_frames,
            fps = fps,
            "screen stream stats"
        );
        self.last_log_at = now;
        self.last_log_published = self.published_frames;
    }
}

/// 待处理关键帧请求的最长保留时间，单位微秒（5 秒）。
///
/// 操作员经 WS 登记后由 UDP 循环每拍取走，正常 1 秒内就会消费。超过
/// 5 秒仍未取走说明该 agent 没有存活的 UDP 通道：新会话的第一帧本来就
/// 是 IDR，丢掉请求不影响画面恢复。设 TTL 还防止伪造 agent_id 把待处理
/// 表撑满后永久挡住真实请求。
const SCREEN_KEYFRAME_REQUEST_TTL_US: u64 = 5_000_000;

/// 待处理关键帧请求表的上限（条目数）。
///
/// 与 UDP 通道表上限 `SCREEN_UDP_MAX_TRACKED_AGENTS` 同一数量级：
/// 正常操作员远达不到这个量，超过后新请求只记 debug 并丢弃，
/// 避免异常调用把进程内存撑大。
const SCREEN_KEYFRAME_REQUEST_MAX_PENDING: usize = 256;

/// 一条等待 UDP 循环取走的操作员关键帧请求。
#[derive(Debug, Clone, Copy)]
struct KeyframeRequest {
    /// 该 agent 累计的请求代际号，从 1 开始；重复请求只递增，不新增条目。
    generation: u64,
    /// 最近一次登记的单调微秒时刻，用来判断 TTL 是否过期。
    requested_at_us: u64,
}

/// 屏幕帧通道。克隆成本很低（内部共享同一个 `Arc`）。
#[derive(Clone, Debug)]
pub struct ScreenFrameHub {
    /// 按 agent 分组的通道表。
    channels: Arc<Mutex<HashMap<u32, AgentChannel>>>,
    /// 操作员通过 WS 登记、等待 UDP 循环取走的关键帧请求。
    ///
    /// 单独一张表而不是挂在 [`AgentChannel`] 上：请求可能在 agent 的
    /// UDP 通道建立之前就到达，挂在通道上会被直接丢掉。
    keyframe_requests: Arc<Mutex<HashMap<u32, KeyframeRequest>>>,
    /// 进程/实例启动时刻，用来生成单调微秒时间戳。
    started_at: Instant,
}

impl Default for ScreenFrameHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenFrameHub {
    /// 新建一个独立通道，测试用；生产路径应使用 [`Self::global`]。
    #[must_use]
    pub fn new() -> Self {
        Self {
            channels: Arc::new(Mutex::new(HashMap::new())),
            keyframe_requests: Arc::new(Mutex::new(HashMap::new())),
            started_at: Instant::now(),
        }
    }

    /// 返回进程级全局通道。
    ///
    /// 2590 回调处理器与 `/ws/screen/{agent_id}` 端点都必须拿这一份，
    /// 否则帧会进到一个没人读取的队列里。
    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<ScreenFrameHub> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    /// 订阅指定 agent 的屏幕帧。
    ///
    /// 返回的 [`ScreenFrameSubscription`] 被丢弃时，底层广播接收端随之释放，
    /// `receiver_count()` 自动减一，无需显式退订（对应 T4.5）。
    #[must_use]
    pub fn subscribe(&self, agent_id: u32) -> ScreenFrameSubscription {
        let (sender, dropped_lagged) = {
            let mut channels = self.lock_channels();
            let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
            (channel.sender.clone(), Arc::clone(&channel.dropped_lagged))
        };
        ScreenFrameSubscription { agent_id, receiver: sender.subscribe(), dropped_lagged }
    }

    /// 当前订阅者数量。
    #[must_use]
    pub fn subscriber_count(&self, agent_id: u32) -> usize {
        let channels = self.lock_channels();
        channels.get(&agent_id).map_or(0, |channel| channel.sender.receiver_count())
    }

    /// 喂入一帧（可能是分片），完成重组后投递。
    ///
    /// 单分片帧（阶段 1a 的全部帧）不经过缓冲，直接投递。
    pub fn ingest(&self, agent_id: u32, frame: ScreenFrame) {
        let now_us = self.now_us();
        let mut channels = self.lock_channels();
        let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
        channel.received_frames += 1;
        match channel.reassembler.feed(frame, now_us) {
            Ok(ScreenReassemblyOutcome::Completed(complete)) => channel.publish(complete),
            Ok(ScreenReassemblyOutcome::Pending { .. }) => {}
            Ok(ScreenReassemblyOutcome::Ignored) => {}
            Err(error) => {
                channel.malformed_frames += 1;
                debug!(%agent_id, %error, "screen frame reassembly failed; dropped");
            }
        }
        channel.maybe_log_stats(agent_id);
    }

    /// 记录一次帧头解析失败。
    ///
    /// 未知 magic、长度不符等错误按协议要求整包丢弃并计数，不能让
    /// 一个坏包把整条 agent 回调链路打挂。
    pub fn record_malformed(&self, agent_id: u32) {
        let mut channels = self.lock_channels();
        let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
        channel.malformed_frames += 1;
    }

    /// 读取指定 agent 的累计统计；从未收到帧时返回全零。
    #[must_use]
    pub fn stats(&self, agent_id: u32) -> ScreenStreamStats {
        let channels = self.lock_channels();
        channels.get(&agent_id).map_or_else(ScreenStreamStats::default, |channel| {
            ScreenStreamStats {
                received_frames: channel.received_frames,
                published_frames: channel.published_frames,
                dropped_no_subscriber: channel.dropped_no_subscriber,
                dropped_lagged: channel.dropped_lagged.load(Ordering::Relaxed),
                malformed_frames: channel.malformed_frames,
            }
        })
    }

    /// 复位指定 agent 的帧序号与未完成分片状态。
    ///
    /// 2590 的 stop/start 会重建 agent 侧推流器，新流 `frame_seq` 从 0 开始；
    /// 若保留上一轮的 `highest_seq_seen`，新帧会全部被判为陈旧而丢弃。
    /// 这里只复位流会话状态：`sender` 与订阅者保持不动，前端无需重连；
    /// 累计统计保留，便于观察整个 teamserver 生命周期的总吞吐。
    ///
    /// 这里**不**复位待处理的操作员关键帧请求：请求可能在 UDP 通道建立
    /// 之前就登记，复位会把它在通道刚建好的瞬间丢掉。待处理请求的生命
    /// 周期由 TTL 与 [`Self::forget_agent`] 管理。
    pub fn reset(&self, agent_id: u32) {
        let mut channels = self.lock_channels();
        if let Some(channel) = channels.get_mut(&agent_id) {
            channel.reassembler.reset();
            debug!(%agent_id, "screen stream reassembler reset for new stream session");
        }
    }

    /// 丢弃一个 agent 的全部通道状态。
    ///
    /// agent 下线时调用，避免长期运行后 `channels` 里堆积已经不会再来的 ID。
    pub fn forget_agent(&self, agent_id: u32) {
        {
            let mut channels = self.lock_channels();
            channels.remove(&agent_id);
        }
        // 待处理请求是进程级表，必须跟着清：agent 已下线，请求不会再有人消费，
        // 留着只会占表位。
        self.lock_keyframe_requests().remove(&agent_id);
    }

    /// 登记一次操作员关键帧（IDR）请求。
    ///
    /// WS 文本帧 `request_keyframe` 走这里。方法只写内存表，不阻塞、不碰
    /// 网络，可以在 WS 读循环里直接调用。同一 agent 的重复请求合并成一条，
    /// 只递增代际号，避免前端连点让 UDP 循环连续重置通道。
    pub fn request_keyframe(&self, agent_id: u32) {
        let now_us = self.now_us();
        let mut pending = self.lock_keyframe_requests();
        // 先清过期条目：伪造 agent_id 最多占用表位到 TTL 到期，不会永久挡住
        // 真实请求。
        pending.retain(|_, request| {
            now_us.saturating_sub(request.requested_at_us) < SCREEN_KEYFRAME_REQUEST_TTL_US
        });

        if let Some(request) = pending.get_mut(&agent_id) {
            request.generation = request.generation.saturating_add(1);
            request.requested_at_us = now_us;
            debug!(
                %agent_id,
                generation = request.generation,
                "screen keyframe request coalesced"
            );
            return;
        }

        if pending.len() >= SCREEN_KEYFRAME_REQUEST_MAX_PENDING {
            debug!(
                %agent_id,
                max = SCREEN_KEYFRAME_REQUEST_MAX_PENDING,
                "screen keyframe request dropped: pending table full"
            );
            return;
        }

        pending.insert(agent_id, KeyframeRequest { generation: 1, requested_at_us: now_us });
        debug!(%agent_id, "screen keyframe request registered");
    }

    /// 取出并清除指定 agent 的待处理关键帧请求。
    ///
    /// UDP 循环每拍对每个通道调用一次：返回 `true` 表示自上次取出后至少
    /// 有一条新请求（多次请求已合并），调用方随即发送 IDR 请求。没有对应
    /// UDP 通道时请求会保留到被取走或 TTL 到期。
    #[must_use]
    pub fn take_keyframe_request(&self, agent_id: u32) -> bool {
        self.take_keyframe_request_at(agent_id, self.now_us())
    }

    /// [`Self::take_keyframe_request`] 的显式时刻版本，便于测试 TTL 行为。
    fn take_keyframe_request_at(&self, agent_id: u32, now_us: u64) -> bool {
        let mut pending = self.lock_keyframe_requests();
        // `KeyframeRequest` 是 `Copy`，先取值再删表，避免同时持有可变借用。
        let Some(request) = pending.get(&agent_id).copied() else {
            return false;
        };
        // 无论是否过期都要移除：过期条目不能一直占着表位。
        pending.remove(&agent_id);
        if now_us.saturating_sub(request.requested_at_us) < SCREEN_KEYFRAME_REQUEST_TTL_US {
            return true;
        }
        debug!(%agent_id, "screen keyframe request expired before a udp channel consumed it");
        false
    }

    /// 当前单调微秒读数。
    fn now_us(&self) -> u64 {
        let micros = self.started_at.elapsed().as_micros();
        u64::try_from(micros).unwrap_or(u64::MAX)
    }

    /// 加锁；锁中毒时取回内部数据继续运行（统计通道不应该因一次 panic 失效）。
    fn lock_channels(&self) -> MutexGuard<'_, HashMap<u32, AgentChannel>> {
        self.channels.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 加锁待处理请求表，锁风格与 [`Self::lock_channels`] 保持一致。
    fn lock_keyframe_requests(&self) -> MutexGuard<'_, HashMap<u32, KeyframeRequest>> {
        self.keyframe_requests.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 一个 agent 屏幕流的订阅句柄。
///
/// 读取端只拿 `Arc<ScreenFrame>`，同一帧在多个订阅者之间共享，不会重复拷贝
/// 几十 KB 的 H.264 负载（对应「每帧只解析一次，广播给所有订阅者」）。
#[derive(Debug)]
pub struct ScreenFrameSubscription {
    /// 订阅的 agent ID。
    agent_id: u32,
    /// 底层广播接收端。
    receiver: broadcast::Receiver<Arc<ScreenFrame>>,
    /// 滞后丢帧计数，与 [`ScreenFrameHub`] 内的统计共享。
    dropped_lagged: Arc<AtomicU64>,
}

impl ScreenFrameSubscription {
    /// 订阅的 agent ID。
    #[must_use]
    pub fn agent_id(&self) -> u32 {
        self.agent_id
    }

    /// 等待下一帧。
    ///
    /// 返回 `None` 表示通道已关闭（发送端被释放）；正常情况下应一直等待。
    /// 消费过慢导致跳帧时，跳过的数量会累加到 `dropped_lagged`，然后继续
    /// 返回仍然可用的最新帧。
    pub async fn recv(&mut self) -> Option<Arc<ScreenFrame>> {
        loop {
            match self.receiver.recv().await {
                Ok(frame) => return Some(frame),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    self.dropped_lagged.fetch_add(skipped, Ordering::Relaxed);
                    debug!(agent_id = self.agent_id, skipped, "screen subscriber lagged");
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一秒包含的微秒数，测试帧用它构造采集时间戳。
    const MICROS_PER_SECOND: u64 = 1_000_000;
    use red_cell_common::demon::ScreenFrameFlags;

    /// 构造一个单分片的测试帧。
    fn single_fragment_frame(frame_seq: u32, payload: &[u8]) -> ScreenFrame {
        ScreenFrame {
            frame_seq,
            capture_ts_us: u64::from(frame_seq) * MICROS_PER_SECOND,
            flags: ScreenFrameFlags::keyframe(),
            fragment_index: 0,
            fragment_total: 1,
            payload: payload.to_vec(),
        }
    }

    /// T4.2：订阅者来不及消费时，旧帧被覆盖，最新帧仍能取到，计数递增。
    #[tokio::test]
    async fn lagging_subscriber_drops_oldest_and_still_receives_newest() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x1234_5678;
        let mut subscription = hub.subscribe(agent_id);

        // 连发 3 帧，容量只有 2，第一帧必然被覆盖。
        for seq in 0..3 {
            hub.ingest(agent_id, single_fragment_frame(seq, b"payload"));
        }

        // 第一次读取会先拿到 Lagged(1)，随后按序拿到最后两帧。
        let first = subscription.recv().await.expect("应取到倒数第二帧");
        let second = subscription.recv().await.expect("应取到最新帧");
        assert_eq!(first.frame_seq, 1);
        assert_eq!(second.frame_seq, 2);
        assert_eq!(hub.stats(agent_id).dropped_lagged, 1);
        assert_eq!(hub.stats(agent_id).published_frames, 3);
    }

    /// T4.3：没有订阅者时帧被丢弃并计数，不占用队列内存。
    #[tokio::test]
    async fn frames_are_dropped_and_counted_without_subscribers() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x2222_3333;
        hub.ingest(agent_id, single_fragment_frame(0, b"payload"));

        let stats = hub.stats(agent_id);
        assert_eq!(stats.received_frames, 1);
        assert_eq!(stats.published_frames, 0);
        assert_eq!(stats.dropped_no_subscriber, 1);
        assert_eq!(hub.subscriber_count(agent_id), 0);
    }

    /// 订阅句柄丢弃后，订阅者计数归零，后续帧重新按「无订阅者」处理。
    #[tokio::test]
    async fn dropping_subscription_removes_subscriber() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x4444_5555;
        let subscription = hub.subscribe(agent_id);
        assert_eq!(hub.subscriber_count(agent_id), 1);
        drop(subscription);
        assert_eq!(hub.subscriber_count(agent_id), 0);

        hub.ingest(agent_id, single_fragment_frame(0, b"payload"));
        assert_eq!(hub.stats(agent_id).dropped_no_subscriber, 1);
    }

    /// 分片帧经通道重组后只投递一次，负载保持完整。
    #[tokio::test]
    async fn fragmented_frame_is_reassembled_before_delivery() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x6666_7777;
        let mut subscription = hub.subscribe(agent_id);

        let mut first = single_fragment_frame(0, b"abc");
        first.fragment_index = 0;
        first.fragment_total = 2;
        let mut second = single_fragment_frame(0, b"def");
        second.fragment_index = 1;
        second.fragment_total = 2;

        hub.ingest(agent_id, first);
        assert_eq!(hub.stats(agent_id).published_frames, 0);
        hub.ingest(agent_id, second);

        let frame = subscription.recv().await.expect("重组完成后应有帧");
        assert_eq!(frame.payload, b"abcdef");
        assert_eq!(hub.stats(agent_id).published_frames, 1);
    }

    /// 2590 stop/start 后 agent 从 0 重新编号，复位后订阅者仍能收到新流。
    #[tokio::test]
    async fn reset_accepts_sequence_restart_without_resubscribe() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0xABCD_1234;
        let mut subscription = hub.subscribe(agent_id);

        hub.ingest(agent_id, single_fragment_frame(3000, b"old"));
        let old = subscription.recv().await.expect("旧流应收到帧");
        assert_eq!(old.frame_seq, 3000);

        // 未复位时 0 号帧会被陈旧检查丢掉；复位后应立即可见。
        hub.reset(agent_id);
        hub.ingest(agent_id, single_fragment_frame(0, b"new"));
        let new = subscription.recv().await.expect("新流应收到帧");
        assert_eq!(new.frame_seq, 0);
        assert_eq!(new.payload, b"new");
        assert_eq!(hub.subscriber_count(agent_id), 1);
    }

    /// 坏帧头只增加失败计数，不影响后续正常帧。
    #[tokio::test]
    async fn malformed_frames_are_counted_without_poisoning_channel() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x8888_9999;
        let mut subscription = hub.subscribe(agent_id);

        hub.record_malformed(agent_id);
        hub.ingest(agent_id, single_fragment_frame(0, b"payload"));

        let frame = subscription.recv().await.expect("坏帧之后仍应收到正常帧");
        assert_eq!(frame.frame_seq, 0);
        assert_eq!(hub.stats(agent_id).malformed_frames, 1);
    }

    /// 一次操作员请求只能被 UDP 循环消费一次，避免同一拍重复发 IDR。
    #[test]
    fn keyframe_request_is_consumed_once() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x1010_2020;

        assert!(!hub.take_keyframe_request(agent_id), "未登记时不应命中");
        hub.request_keyframe(agent_id);
        assert!(hub.take_keyframe_request(agent_id), "首次取出应命中");
        assert!(!hub.take_keyframe_request(agent_id), "同一请求只能消费一次");
    }

    /// 同一 agent 的重复登记合并成一条，只消费一次。
    #[test]
    fn repeated_keyframe_requests_coalesce_into_one() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x3030_4040;

        hub.request_keyframe(agent_id);
        hub.request_keyframe(agent_id);
        hub.request_keyframe(agent_id);
        assert!(hub.take_keyframe_request(agent_id), "合并后的请求仍应命中");
        assert!(!hub.take_keyframe_request(agent_id), "合并后也只消费一次");
    }

    /// 超过 TTL 仍未取走的请求视为过期，取出时不命中并清掉条目。
    #[test]
    fn expired_keyframe_request_is_discarded() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x5050_6060;

        hub.request_keyframe(agent_id);
        let after_ttl = hub.now_us() + SCREEN_KEYFRAME_REQUEST_TTL_US;
        assert!(!hub.take_keyframe_request_at(agent_id, after_ttl), "TTL 到期后不应再交付");
        // 过期条目已被移除，后续正常时刻也不应命中。
        assert!(!hub.take_keyframe_request(agent_id));
    }

    /// agent 下线时待处理请求一并清理，避免表无界增长。
    #[test]
    fn forget_agent_clears_pending_keyframe_request() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x7070_8080;

        hub.request_keyframe(agent_id);
        hub.forget_agent(agent_id);
        assert!(!hub.take_keyframe_request(agent_id), "forget_agent 后不能残留请求");
    }

    /// 新 UDP 通道建立时的 reset 不能丢掉已登记请求（无通道时保留语义）。
    #[test]
    fn reset_keeps_pending_keyframe_request() {
        let hub = ScreenFrameHub::new();
        let agent_id = 0x9090_A0A0;

        hub.request_keyframe(agent_id);
        hub.reset(agent_id);
        assert!(hub.take_keyframe_request(agent_id), "reset 只复位流会话状态，不丢待处理请求");
    }
}
