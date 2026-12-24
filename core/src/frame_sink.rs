//! 屏幕帧快照槽（S8 精简版）：2590 回调 -> 每 agent 最新完整帧 -> 消费方按需拉取。
//!
//! 为什么绕开 EventBus：EventBus 是容量 256 的通用广播，满了会随机丢事件；
//! 屏幕流需要「只保留最新一帧」的背压语义，而且二进制帧不应该被 base64 塞进
//! JSON（体积 +33%）。设计细节见 `docs/SCREEN-STREAM-PROTOCOL.md` §1.1 与 §4。
//!
//! 单机单用户收敛后不再有 WebSocket 推流端点：帧只落在本模块的槽里，
//! Tauri 侧（P4）通过控制面命令按需拉取 [`FrameSink::latest`]。这样：
//! - 没有订阅者时不做任何广播与唤醒，空闲开销接近零；
//! - 消费端慢或暂停时自然只看到最新帧，不会积压延迟；
//! - 帧不进入数据库，也不进入审计日志。
//!
//! 一个 teamserver 进程只应有一个全局槽（[`FrameSink::global`]），因为 agent
//! 回调处理器与 UDP 中继必须看到同一份状态。测试可以调用 [`FrameSink::new`]
//! 建独立实例，互不影响。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use red_cell_common::demon::{ScreenFrame, ScreenFrameReassembler, ScreenReassemblyOutcome};
use serde::Serialize;
use tokio::sync::{Notify, mpsc, watch};
use tracing::{debug, info, warn};

/// 统计日志的最小间隔。
///
/// 每帧都打日志会把磁盘写满，5 秒一次足够复盘吞吐与失败趋势。
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// 实时订阅者的有序帧队列容量（帧数）。
///
/// 为什么用有界 `mpsc` 而不是单槽 `watch`：H.264 帧间存在 P 帧参考链，
/// 60/90 fps 下如果 IPC 消费偶尔抖动 20 ms，单槽覆盖会静默丢掉一帧 P 帧，
/// 直接导致后续整组 GOP 花屏或触发 freeze。16 帧在 60 fps 约 266 ms、90 fps
/// 约 177 ms，既吸收前端短时抖动，又把最大排队延迟封死在有界范围内。
const FRAME_SINK_SUBSCRIBER_CAPACITY: usize = 16;

/// 每个 agent 允许排队的下行 KCP 实时消息上限（条）。
///
/// 128 条在 125 Hz 输入频率下约 1 秒缓冲；超限时拒绝入队并让上层回落 HTTP，
/// 避免异常高频输入撑爆内存。
const SCREEN_KCP_DOWNLINK_CAPACITY: usize = 128;

/// 单条等待通过屏幕 UDP/KCP 通道下发给 agent 的实时消息（例如 2600 键鼠输入）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KcpDownlinkMessage {
    /// KCP 业务通道号（例如 `2600` 屏幕输入）。
    pub channel: u32,
    /// 请求序号（v2 头字段，输入批次无回执时为 0）。
    pub request_id: u32,
    /// 业务层原始二进制载荷。
    pub payload: Vec<u8>,
}

/// 屏幕 UDP 通道的实时传输遥测快照（供前端底栏展示延迟与链路质量）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenUdpMetrics {
    /// 当前是否已建立活跃的 UDP 屏幕通道。
    pub udp_active: bool,
    /// KCP 测得的平滑往返时延（毫秒）；尚未采到样本或未走 UDP 时为 `None`。
    pub rtt_ms: Option<u32>,
    /// UDP 通道累计因重组超时丢弃的帧数。
    pub frames_dropped: u64,
    /// FEC 纠删码成功救回的帧数。
    pub fec_recoveries: u64,
    /// 发出的 NACK 重传请求次数。
    pub nacks_sent: u64,
    /// 目标机当前检测到的可用显示器总数（至少为 1）。
    pub monitor_count: u8,
    /// 目标机当前正在推流的显示器下标（0=主屏，1..N=副屏）。
    pub active_monitor: u8,
}

impl Default for ScreenUdpMetrics {
    fn default() -> Self {
        Self {
            udp_active: false,
            rtt_ms: None,
            frames_dropped: 0,
            fec_recoveries: 0,
            nacks_sent: 0,
            monitor_count: 1,
            active_monitor: 0,
        }
    }
}

/// 单个 agent 的屏幕帧累计计数。
///
/// 只统计「收到 / 入库 / 坏帧」三类，订阅者相关的丢帧计数在单用户架构下
/// 已无意义，不再保留。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameSinkStats {
    /// 收到的 2590 回调帧数（含分片）。
    pub received_frames: u64,
    /// 成功重组并写入快照槽的完整帧数。
    pub stored_frames: u64,
    /// 帧头解析失败或分片重组失败的次数。
    pub malformed_frames: u64,
}

/// 单个 agent 的屏幕帧订阅句柄：有界有序推送队列 + 重复挂接代次取消。
pub struct FrameSubscription {
    /// 按到达顺序排列的完整帧接收端，避免 60/90 fps 下覆盖丢失中间 P 帧。
    pub frames: mpsc::Receiver<Arc<ScreenFrame>>,
    /// 同 agent 重复挂接推送通道时的取消信号；`changed()` 触发即退出旧推送任务。
    pub cancel: watch::Receiver<u64>,
}

/// 单个 agent 的屏幕帧状态。
#[derive(Debug)]
struct AgentChannel {
    /// 最新一帧完整画面；还没有完整帧时为 `None`。
    ///
    /// 用 `Arc` 保存，消费方取走的是同一份负载的引用，不会重复拷贝几十 KB
    /// 的 H.264 数据。
    latest: Option<Arc<ScreenFrame>>,
    /// 当前活跃订阅者的有界有序发送端；无订阅者或对端已退出时为 `None`。
    subscriber_tx: Option<mpsc::Sender<Arc<ScreenFrame>>>,
    /// 订阅队列溢出后置位：丢弃后续残缺 P 帧，直到下一个关键帧（IDR）重新对齐参考链。
    subscriber_needs_idr: bool,
    /// 推送订阅代次：重新 attach 时递增，令旧推送任务自动退出不泄漏。
    attach_gen: watch::Sender<u64>,
    /// 分片重组器，只服务这一个 agent。
    reassembler: ScreenFrameReassembler,
    /// 累计收到的帧数。
    received_frames: u64,
    /// 累计写入快照槽的完整帧数。
    stored_frames: u64,
    /// 累计解析/重组失败次数。
    malformed_frames: u64,
    /// 上一次打印统计日志的时刻。
    last_log_at: Instant,
    /// 上一次打印统计日志时的 `stored_frames`，用来算瞬时 fps。
    last_log_stored: u64,
    /// 最近一次由 UDP 服务上报的传输遥测快照（含是否活跃与实时 RTT）。
    udp_metrics: ScreenUdpMetrics,
    /// 等待通过 UDP/KCP 通道即时下发给 agent 的消息队列（2600 键鼠输入等）。
    downlink_queue: VecDeque<KcpDownlinkMessage>,
}

impl AgentChannel {
    /// 新建一个空状态。
    fn new() -> Self {
        let (attach_gen, _) = watch::channel(0u64);
        Self {
            latest: None,
            subscriber_tx: None,
            subscriber_needs_idr: false,
            attach_gen,
            reassembler: ScreenFrameReassembler::new(),
            received_frames: 0,
            stored_frames: 0,
            malformed_frames: 0,
            last_log_at: Instant::now(),
            last_log_stored: 0,
            udp_metrics: ScreenUdpMetrics::default(),
            downlink_queue: VecDeque::new(),
        }
    }

    /// 写入最新完整帧并按序投递给当前实时订阅者。
    ///
    /// 返回 `true` 表示订阅者队列已满并触发了断链丢帧，调用方应在释放锁后
    /// 调用 [`FrameSink::request_keyframe`] 通知发端补发 IDR 恢复解码参考链。
    fn store(&mut self, agent_id: u32, frame: ScreenFrame) -> bool {
        let shared = Arc::new(frame);
        let is_keyframe = shared.flags.is_keyframe();
        self.latest = Some(Arc::clone(&shared));
        self.stored_frames += 1;

        let Some(tx) = self.subscriber_tx.as_ref() else {
            return false;
        };

        if self.subscriber_needs_idr && !is_keyframe {
            return false;
        }

        match tx.try_send(shared) {
            Ok(()) => {
                if is_keyframe {
                    self.subscriber_needs_idr = false;
                }
                false
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                let first_overflow = !self.subscriber_needs_idr;
                self.subscriber_needs_idr = true;
                if first_overflow {
                    warn!(
                        %agent_id,
                        capacity = FRAME_SINK_SUBSCRIBER_CAPACITY,
                        "screen frame subscriber queue full; dropping delta frames and requesting IDR"
                    );
                }
                // 首次溢出或关键帧自身也没挤进去时请求新的 IDR，避免队列恢复后一直空等。
                first_overflow || is_keyframe
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.subscriber_tx = None;
                self.subscriber_needs_idr = false;
                false
            }
        }
    }

    /// 每 [`STATS_LOG_INTERVAL`] 打印一次汇总，避免逐帧刷日志。
    fn maybe_log_stats(&mut self, agent_id: u32) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_log_at);
        if elapsed < STATS_LOG_INTERVAL {
            return;
        }
        let stored_delta = self.stored_frames.saturating_sub(self.last_log_stored);
        let fps = stored_delta as f64 / elapsed.as_secs_f64();
        info!(
            %agent_id,
            received = self.received_frames,
            stored = self.stored_frames,
            malformed = self.malformed_frames,
            fps = fps,
            "screen frame sink stats"
        );
        self.last_log_at = now;
        self.last_log_stored = self.stored_frames;
    }
}

/// 待处理关键帧请求的最长保留时间，单位微秒（5 秒）。
///
/// 消费方（Tauri 控制面）登记后由 UDP 循环每拍取走，正常 1 秒内就会消费。
/// 超过 5 秒仍未取走说明该 agent 没有存活的 UDP 通道：新会话的第一帧本来
/// 就是 IDR，丢掉请求不影响画面恢复。设 TTL 还防止伪造 agent_id 把待处理
/// 表撑满后永久挡住真实请求。
const SCREEN_KEYFRAME_REQUEST_TTL_US: u64 = 5_000_000;

/// 待处理关键帧请求表的上限（条目数）。
///
/// 与 UDP 通道表上限 `SCREEN_UDP_MAX_TRACKED_AGENTS` 同一数量级：
/// 正常单用户远达不到这个量，超过后新请求只记 debug 并丢弃，
/// 避免异常调用把进程内存撑大。
const SCREEN_KEYFRAME_REQUEST_MAX_PENDING: usize = 256;

/// 一条等待 UDP 循环取走的关键帧请求。
#[derive(Debug, Clone, Copy)]
struct KeyframeRequest {
    /// 该 agent 累计的请求代际号，从 1 开始；重复请求只递增，不新增条目。
    generation: u64,
    /// 最近一次登记的单调微秒时刻，用来判断 TTL 是否过期。
    requested_at_us: u64,
}

/// 屏幕帧快照槽。克隆成本很低（内部共享同一个 `Arc`）。
#[derive(Clone, Debug)]
pub struct FrameSink {
    /// 按 agent 分组的快照与统计。
    channels: Arc<Mutex<HashMap<u32, AgentChannel>>>,
    /// 消费方登记、等待 UDP 循环取走的关键帧请求。
    ///
    /// 单独一张表而不是挂在 [`AgentChannel`] 上：请求可能在 agent 的
    /// UDP 通道建立之前就到达，挂在通道上会被直接丢掉。
    keyframe_requests: Arc<Mutex<HashMap<u32, KeyframeRequest>>>,
    /// 进程/实例启动时刻，用来生成单调微秒时间戳。
    started_at: Instant,
    /// 下行 KCP 队列唤醒器：有新的 2600 输入等消息入队时立即唤醒 UDP 主循环。
    downlink_notify: Arc<Notify>,
}

impl Default for FrameSink {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSink {
    /// 新建一个独立槽，测试用；生产路径应使用 [`Self::global`]。
    #[must_use]
    pub fn new() -> Self {
        Self {
            channels: Arc::new(Mutex::new(HashMap::new())),
            keyframe_requests: Arc::new(Mutex::new(HashMap::new())),
            started_at: Instant::now(),
            downlink_notify: Arc::new(Notify::new()),
        }
    }

    /// 返回进程级全局槽。
    ///
    /// 2590 回调处理器、UDP 中继与消费方都必须拿这一份，否则帧会进到
    /// 一个没人读取的槽里。
    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<FrameSink> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    /// 喂入一帧（可能是分片），完成重组后刷新快照。
    ///
    /// 单分片帧（阶段 1a 的全部帧）不经过缓冲，直接写入。
    pub fn ingest(&self, agent_id: u32, frame: ScreenFrame) {
        let now_us = self.now_us();
        let need_idr = {
            let mut channels = self.lock_channels();
            let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
            channel.received_frames += 1;
            let need_idr = match channel.reassembler.feed(frame, now_us) {
                Ok(ScreenReassemblyOutcome::Completed(complete)) => {
                    channel.store(agent_id, complete)
                }
                Ok(ScreenReassemblyOutcome::Pending { .. }) => false,
                Ok(ScreenReassemblyOutcome::Ignored) => false,
                Err(error) => {
                    channel.malformed_frames += 1;
                    debug!(%agent_id, %error, "screen frame reassembly failed; dropped");
                    false
                }
            };
            channel.maybe_log_stats(agent_id);
            need_idr
        };
        // 释放 channels 锁后再登记 IDR 请求，避免跨锁顺序依赖。
        if need_idr {
            self.request_keyframe(agent_id);
        }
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

    /// 取指定 agent 的最新完整帧；从未收到完整帧时返回 `None`。
    ///
    /// 消费方拿到的是 `Arc` 克隆，与槽内是同一份负载，不产生拷贝。
    /// 若取到的帧不是关键帧（`flags.is_keyframe()` 为假）且手里还没有
    /// 可解码的 IDR，应先调用 [`Self::request_keyframe`] 再等下一帧。
    #[must_use]
    pub fn latest(&self, agent_id: u32) -> Option<Arc<ScreenFrame>> {
        let channels = self.lock_channels();
        channels.get(&agent_id).and_then(|channel| channel.latest.clone())
    }

    /// 订阅指定 agent 的屏幕帧推送（有界有序 `mpsc`，保 P 帧完整不乱序）。
    ///
    /// 若该 agent 尚未推过帧会先建占位槽，保证前端在发 `2590 start` 前就能挂好通道；
    /// 同 agent 重复订阅会自动递增代次取消旧推送任务。若槽内最新帧已是关键帧，
    /// 会立即预塞进新队列缩短首帧等待；若最新帧是 P 帧，则主动登记一次 IDR 请求。
    #[must_use]
    pub fn subscribe(&self, agent_id: u32) -> FrameSubscription {
        let (subscription, need_idr) = {
            let mut channels = self.lock_channels();
            let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
            channel.attach_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
            let (tx, rx) = mpsc::channel(FRAME_SINK_SUBSCRIBER_CAPACITY);
            let mut need_idr = false;
            if let Some(latest) = channel.latest.as_ref() {
                if latest.flags.is_keyframe() {
                    let _ = tx.try_send(Arc::clone(latest));
                    channel.subscriber_needs_idr = false;
                } else {
                    // 槽里只有 P 帧：对新挂接的前端解码器无参考意义，直接触发一次 IDR 恢复。
                    channel.subscriber_needs_idr = true;
                    need_idr = true;
                }
            } else {
                channel.subscriber_needs_idr = false;
            }
            channel.subscriber_tx = Some(tx);
            (FrameSubscription { frames: rx, cancel: channel.attach_gen.subscribe() }, need_idr)
        };
        if need_idr {
            self.request_keyframe(agent_id);
        }
        subscription
    }

    /// 读取指定 agent 的累计统计；从未收到帧时返回全零。
    #[must_use]
    pub fn stats(&self, agent_id: u32) -> FrameSinkStats {
        let channels = self.lock_channels();
        channels.get(&agent_id).map_or_else(FrameSinkStats::default, |channel| FrameSinkStats {
            received_frames: channel.received_frames,
            stored_frames: channel.stored_frames,
            malformed_frames: channel.malformed_frames,
        })
    }

    /// 复位指定 agent 的帧序号与未完成分片状态，并清空旧快照。
    ///
    /// 2590 的 stop/start 会重建 agent 侧推流器，新流 `frame_seq` 从 0 开始；
    /// 若保留上一轮的 `highest_seq_seen`，新帧会全部被判为陈旧而丢弃。
    /// 旧快照一并清掉：停流之后不应再向消费方展示已经过期的画面。
    /// 累计统计保留，便于观察整个 teamserver 生命周期的总吞吐。
    ///
    /// 这里**不**复位待处理的关键帧请求：请求可能在 UDP 通道建立
    /// 之前就登记，复位会把它在通道刚建好的瞬间丢掉。待处理请求的生命
    /// 周期由 TTL 与 [`Self::forget_agent`] 管理。
    pub fn reset(&self, agent_id: u32) {
        let mut channels = self.lock_channels();
        if let Some(channel) = channels.get_mut(&agent_id) {
            channel.reassembler.reset();
            channel.latest = None;
            channel.subscriber_needs_idr = false;
            debug!(%agent_id, "screen frame sink reset for new stream session");
        }
    }

    /// 丢弃一个 agent 的全部状态。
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

    /// 登记一次关键帧（IDR）请求。
    ///
    /// Tauri 控制面命令走这里（P4 接入）。方法只写内存表，不阻塞、不碰
    /// 网络，可以直接在异步命令里调用。同一 agent 的重复请求合并成一条，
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

    /// 写入指定 agent 的 UDP 通道遥测快照（由 `ScreenUdpServer` 定时刷新）。
    ///
    /// 保留已有 `monitor_count` / `active_monitor`：显示器元数据由 agent 经 KCP 上报，
    /// 定时遥测刷新不应将其覆盖回默认值。
    pub fn set_udp_metrics(&self, agent_id: u32, mut metrics: ScreenUdpMetrics) {
        let mut channels = self.lock_channels();
        let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
        if metrics.monitor_count == 0 {
            metrics.monitor_count = channel.udp_metrics.monitor_count.max(1);
            metrics.active_monitor = channel.udp_metrics.active_monitor;
        }
        channel.udp_metrics = metrics;
    }

    /// 更新指定 agent 上报的显示器总数与当前采集屏下标（来自 KCP 2605 上行遥测）。
    pub fn set_monitor_info(&self, agent_id: u32, monitor_count: u8, active_monitor: u8) {
        let mut channels = self.lock_channels();
        let channel = channels.entry(agent_id).or_insert_with(AgentChannel::new);
        let count = monitor_count.max(1);
        channel.udp_metrics.monitor_count = count;
        channel.udp_metrics.active_monitor = active_monitor.min(count.saturating_sub(1));
    }

    /// 标记指定 agent 的 UDP 通道已断开并清空未发出的实时下行消息。
    pub fn clear_udp_active(&self, agent_id: u32) {
        let mut channels = self.lock_channels();
        if let Some(channel) = channels.get_mut(&agent_id) {
            channel.udp_metrics.udp_active = false;
            channel.udp_metrics.rtt_ms = None;
            channel.downlink_queue.clear();
        }
    }

    /// 读取指定 agent 的最新 UDP 传输遥测快照。
    #[must_use]
    pub fn udp_metrics(&self, agent_id: u32) -> ScreenUdpMetrics {
        let channels = self.lock_channels();
        channels
            .get(&agent_id)
            .map_or_else(ScreenUdpMetrics::default, |channel| channel.udp_metrics)
    }

    /// 尝试把一条实时消息排入指定 agent 的 UDP/KCP 下行队列并立即唤醒 UDP 主循环。
    ///
    /// 返回 `Ok(())` 表示已成功走实时通道（无需再走 HTTP 300ms 轮询）；
    /// 返回 `Err(payload)` 表示该 agent 当前没有活跃 UDP 通道或下行队列已满，
    /// 调用方原样拿回 `payload` 回落到 HTTP 任务队列。
    pub fn try_enqueue_kcp_downlink(
        &self,
        agent_id: u32,
        channel: u32,
        request_id: u32,
        payload: Vec<u8>,
    ) -> Result<(), Vec<u8>> {
        let enqueued = {
            let mut channels = self.lock_channels();
            let Some(entry) = channels.get_mut(&agent_id) else {
                return Err(payload);
            };
            if !entry.udp_metrics.udp_active
                || entry.downlink_queue.len() >= SCREEN_KCP_DOWNLINK_CAPACITY
            {
                return Err(payload);
            }
            entry.downlink_queue.push_back(KcpDownlinkMessage { channel, request_id, payload });
            true
        };
        if enqueued {
            self.downlink_notify.notify_one();
        }
        Ok(())
    }

    /// 取走指定 agent 的全部待发下行 KCP 消息（由 `ScreenUdpServer` 每拍调用）。
    #[must_use]
    pub fn take_kcp_downlinks(&self, agent_id: u32) -> Vec<KcpDownlinkMessage> {
        let mut channels = self.lock_channels();
        let Some(entry) = channels.get_mut(&agent_id) else {
            return Vec::new();
        };
        entry.downlink_queue.drain(..).collect()
    }

    /// 返回下行队列唤醒器，供 `ScreenUdpServer::run` 接入 `tokio::select!` 毫秒级响应。
    #[must_use]
    pub fn downlink_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.downlink_notify)
    }

    /// 加锁；锁中毒时取回内部数据继续运行（帧槽不应该因一次 panic 失效）。
    fn lock_channels(&self) -> MutexGuard<'_, HashMap<u32, AgentChannel>> {
        self.channels.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 加锁待处理请求表，锁风格与 [`Self::lock_channels`] 保持一致。
    fn lock_keyframe_requests(&self) -> MutexGuard<'_, HashMap<u32, KeyframeRequest>> {
        self.keyframe_requests.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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

    /// 连续喂入多帧时，槽里只保留最后一帧，写入计数递增。
    #[test]
    fn ingest_overwrites_previous_snapshot() {
        let hub = FrameSink::new();
        let agent_id = 0x1234_5678;

        for seq in 0..3 {
            hub.ingest(agent_id, single_fragment_frame(seq, b"payload"));
        }

        let latest = hub.latest(agent_id).expect("应保留最新一帧");
        assert_eq!(latest.frame_seq, 2);
        let stats = hub.stats(agent_id);
        assert_eq!(stats.received_frames, 3);
        assert_eq!(stats.stored_frames, 3);
    }

    /// 没有消费方时帧照样写入快照，下一次拉取直接拿到最新画面。
    #[test]
    fn frame_is_stored_without_consumers() {
        let hub = FrameSink::new();
        let agent_id = 0x2222_3333;

        hub.ingest(agent_id, single_fragment_frame(0, b"payload"));

        assert!(hub.latest(agent_id).is_some(), "单用户架构下无需订阅者也能取到帧");
        assert_eq!(hub.stats(agent_id).received_frames, 1);
        assert_eq!(hub.stats(agent_id).stored_frames, 1);
    }

    /// 分片帧在完成重组前不进快照，重组后负载保持完整。
    #[test]
    fn fragmented_frame_is_reassembled_before_storing() {
        let hub = FrameSink::new();
        let agent_id = 0x6666_7777;

        let mut first = single_fragment_frame(0, b"abc");
        first.fragment_index = 0;
        first.fragment_total = 2;
        let mut second = single_fragment_frame(0, b"def");
        second.fragment_index = 1;
        second.fragment_total = 2;

        hub.ingest(agent_id, first);
        assert!(hub.latest(agent_id).is_none(), "首片不足以构成完整帧");
        assert_eq!(hub.stats(agent_id).stored_frames, 0);

        hub.ingest(agent_id, second);
        let frame = hub.latest(agent_id).expect("重组完成后应有帧");
        assert_eq!(frame.payload, b"abcdef");
        assert_eq!(hub.stats(agent_id).stored_frames, 1);
    }

    /// 2590 stop/start 后 agent 从 0 重新编号，复位后新流第一帧即可入库。
    #[test]
    fn reset_accepts_sequence_restart() {
        let hub = FrameSink::new();
        let agent_id = 0xABCD_1234;

        hub.ingest(agent_id, single_fragment_frame(3000, b"old"));
        assert_eq!(hub.latest(agent_id).expect("旧流应有帧").frame_seq, 3000);

        // 未复位时 0 号帧会被陈旧检查丢掉；复位后应立即可见。
        hub.reset(agent_id);
        assert!(hub.latest(agent_id).is_none(), "复位应清掉过期快照");
        hub.ingest(agent_id, single_fragment_frame(0, b"new"));
        let new = hub.latest(agent_id).expect("新流应入库");
        assert_eq!(new.frame_seq, 0);
        assert_eq!(new.payload, b"new");
    }

    /// 坏帧头只增加失败计数，不影响后续正常帧。
    #[test]
    fn malformed_frames_are_counted_without_poisoning_channel() {
        let hub = FrameSink::new();
        let agent_id = 0x8888_9999;

        hub.record_malformed(agent_id);
        hub.ingest(agent_id, single_fragment_frame(0, b"payload"));

        let frame = hub.latest(agent_id).expect("坏帧之后仍应收到正常帧");
        assert_eq!(frame.frame_seq, 0);
        assert_eq!(hub.stats(agent_id).malformed_frames, 1);
    }

    /// 一次关键帧请求只能被 UDP 循环消费一次，避免同一拍重复发 IDR。
    #[test]
    fn keyframe_request_is_consumed_once() {
        let hub = FrameSink::new();
        let agent_id = 0x1010_2020;

        assert!(!hub.take_keyframe_request(agent_id), "未登记时不应命中");
        hub.request_keyframe(agent_id);
        assert!(hub.take_keyframe_request(agent_id), "首次取出应命中");
        assert!(!hub.take_keyframe_request(agent_id), "同一请求只能消费一次");
    }

    /// 同一 agent 的重复登记合并成一条，只消费一次。
    #[test]
    fn repeated_keyframe_requests_coalesce_into_one() {
        let hub = FrameSink::new();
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
        let hub = FrameSink::new();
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
        let hub = FrameSink::new();
        let agent_id = 0x7070_8080;

        hub.request_keyframe(agent_id);
        hub.forget_agent(agent_id);
        assert!(!hub.take_keyframe_request(agent_id), "forget_agent 后不能残留请求");
    }

    /// 新 UDP 通道建立时的 reset 不能丢掉已登记请求（无通道时保留语义）。
    #[test]
    fn reset_keeps_pending_keyframe_request() {
        let hub = FrameSink::new();
        let agent_id = 0x9090_A0A0;

        hub.request_keyframe(agent_id);
        hub.reset(agent_id);
        assert!(hub.take_keyframe_request(agent_id), "reset 只复位流会话状态，不丢待处理请求");
    }

    /// 构造一个单分片的非关键帧（P 帧），用于验证有序队列与溢出 IDR 恢复。
    fn single_fragment_delta_frame(frame_seq: u32, payload: &[u8]) -> ScreenFrame {
        ScreenFrame {
            frame_seq,
            capture_ts_us: u64::from(frame_seq) * MICROS_PER_SECOND,
            flags: ScreenFrameFlags::default(),
            fragment_index: 0,
            fragment_total: 1,
            payload: payload.to_vec(),
        }
    }

    /// 订阅者应按序收到所有 P 帧，重复订阅会取消旧代次并向新订阅者预塞最新关键帧。
    #[test]
    fn subscribe_delivers_ordered_frames_and_cancels_previous_generation() {
        let hub = FrameSink::new();
        let agent_id = 0xABCD_0001;

        let mut first = hub.subscribe(agent_id);
        assert!(first.frames.try_recv().is_err());

        hub.ingest(agent_id, single_fragment_frame(1, &[0x00, 0x00, 0x00, 0x01, 0x67]));
        hub.ingest(agent_id, single_fragment_delta_frame(2, &[0x00, 0x00, 0x00, 0x01, 0x41]));
        hub.ingest(agent_id, single_fragment_delta_frame(3, &[0x00, 0x00, 0x00, 0x01, 0x41]));

        assert_eq!(first.frames.try_recv().expect("应先收到关键帧 1").frame_seq, 1);
        assert_eq!(first.frames.try_recv().expect("应按序收到 P 帧 2").frame_seq, 2);
        assert_eq!(first.frames.try_recv().expect("应按序收到 P 帧 3").frame_seq, 3);

        // 写入新关键帧后二次订阅，应取消旧代次并预塞最新关键帧。
        hub.ingest(agent_id, single_fragment_frame(4, &[0x00, 0x00, 0x00, 0x01, 0x67]));
        let mut second = hub.subscribe(agent_id);
        assert!(first.cancel.has_changed().expect("cancel watch open"));
        assert_eq!(second.frames.try_recv().expect("新订阅应预塞最新关键帧").frame_seq, 4);
    }

    /// 订阅者队列满时应自动登记 IDR 请求，跳过残缺 P 帧，直到新关键帧恢复投递。
    #[test]
    fn subscriber_queue_overflow_requests_idr_and_recovers_on_keyframe() {
        let hub = FrameSink::new();
        let agent_id = 0xABCD_0002;
        let mut sub = hub.subscribe(agent_id);

        // 填满队列：第 0 帧为关键帧，后续全部为 P 帧。
        hub.ingest(agent_id, single_fragment_frame(0, b"idr0"));
        for seq in 1..FRAME_SINK_SUBSCRIBER_CAPACITY as u32 {
            hub.ingest(agent_id, single_fragment_delta_frame(seq, b"delta"));
        }
        assert!(!hub.take_keyframe_request(agent_id), "队列未满时不应提前要关键帧");

        // 再多推一帧 P 帧触发溢出，必须自动登记关键帧请求。
        let overflow_seq = FRAME_SINK_SUBSCRIBER_CAPACITY as u32;
        hub.ingest(agent_id, single_fragment_delta_frame(overflow_seq, b"overflow"));
        assert!(hub.take_keyframe_request(agent_id), "溢出后必须请求 IDR 恢复参考链");

        // 消费方清空队列后，发来的残缺 P 帧仍应被丢弃，不能喂给前端破坏参考链。
        while sub.frames.try_recv().is_ok() {}
        hub.ingest(agent_id, single_fragment_delta_frame(overflow_seq + 1, b"broken_delta"));
        assert!(sub.frames.try_recv().is_err(), "新 IDR 到达前的残缺 P 帧应被跳过");

        // 新的关键帧与紧随其后的 P 帧恢复正常按序投递。
        hub.ingest(agent_id, single_fragment_frame(overflow_seq + 2, b"idr_recover"));
        hub.ingest(agent_id, single_fragment_delta_frame(overflow_seq + 3, b"delta_ok"));
        assert_eq!(sub.frames.try_recv().expect("恢复 IDR 应送达").frame_seq, overflow_seq + 2);
        assert_eq!(sub.frames.try_recv().expect("恢复后 P 帧应送达").frame_seq, overflow_seq + 3);
    }
}
