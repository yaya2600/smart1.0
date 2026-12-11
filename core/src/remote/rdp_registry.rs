//! RDP 连接表：进程内保存 `Arc<RdpConnection>`，并由每个会话自己的帧泵把最新画面留在内存。
//!
//! 为什么单独成表：命令层是无状态的参数装配层，不持有长连接；RDP 需要
//! 「一条连接 + 一个持续收帧的任务 + 一份最新帧缓存」，这三样必须活到会话关闭。
//! 表只在单进程内存里存在，进程退出即消失，不做持久化（持久化的是目标簿与保险箱）。
//!
//! 前端每次轮询只拿「比上次新的帧」，靠 [`RdpSlot::last_delivered`] 去重；
//! 否则同一帧会被反复编成 JPEG 回传，白白吃掉 CPU 与 IPC 带宽。
//!
//! 连接句柄本身可以 `Arc` 共享：socket 由会话任务独占，句柄只投递意图。
//! 这里用 std 锁保存 `Arc`，锁内只复制引用（引用计数 +1），绝不复制帧缓冲、
//! 绝不在锁内 await。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::remote::REMOTE_LOG_TARGET;
use crate::remote::input::RdpInputEvent;
use crate::remote::rdp::error::{RDP_CLOSED, RDP_IO_ERROR, RDP_PROTOCOL_ERROR, RdpError};
use crate::remote::rdp::frame::{BYTES_PER_PIXEL, DirtyArea, FrameUpdate, RectFormat, RectPayload};
use crate::remote::rdp::{RdpConnectOptions, RdpConnection, RdpFrame, RdpPointer};

/// 命令层按全路径 `remote::rdp_registry::encode_frame_jpeg` 引用；
/// 实现搬到 `rdp::frame_jpeg` 后保持这条路径不变。
pub use crate::remote::rdp::frame_jpeg::encode_frame_jpeg;
/// 复用输出缓冲的版本：高频取帧路径用它，省掉每帧一次输出缓冲扩容。
pub use crate::remote::rdp::frame_jpeg::encode_frame_jpeg_into;

/// 单次等帧的超时：既决定空闲时的 CPU 占用，也决定首帧最多晚多久被取到。
///
/// 200 ms 是折中值：再短会让帧泵每秒空转几十次，再长会让拖窗口这类连续画面
/// 出现肉眼可感的卡顿。
pub const FRAME_WAIT_TIMEOUT: Duration = Duration::from_millis(200);

/// 帧率统计窗口：每秒落一条日志，直接回答「帧率到底多少」。
/// 只影响日志密度，不影响取帧节奏与画面。
const FPS_REPORT_INTERVAL: Duration = Duration::from_secs(1);

/// 连续多少次「取帧报错」才判定链路僵死并停泵。
///
/// 150 次按 [`FRAME_WAIT_TIMEOUT`] 折算约 30 秒。只统计真实错误：RDP 服务端
/// 在画面完全静止时本来就不推帧，`Ok(None)` 不算失败——旧实现把两者混在一起，
/// 无人操作半分钟就会误杀一条健康会话，用户再点就没有任何响应。
pub const FRAME_PUMP_MAX_ERRORS: u32 = 150;

/// 关闭时等待帧泵任务退出的上限。
///
/// 帧泵可能正卡在一次 [`FRAME_WAIT_TIMEOUT`] 的等帧里；500 ms 足够它走完当前
/// 窗口并看到 `alive = false`。超时说明任务卡在别处，直接 abort。
const PUMP_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

/// 判定「画面变了」的变化像素占比阈值：千分之一。
///
/// 再低会把抗锯齿、光标闪烁这类单像素抖动当成真变化；再高会漏掉小按钮的
/// 状态切换。占比大于零即至少有一个像素变化，所以这里只比对比例。
const CHANGED_RATIO_THRESHOLD: f32 = 0.001;

/// 「会话还没收到第一帧」的稳定错误码。
///
/// 画面判定是轮询式的：刚发出动作时基准帧可能还没到，这是瞬态而不是失败，
/// 调用方看到这个码应当继续等，而不是把步骤判死。
pub const RDP_FRAME_PENDING: &str = "RDP_FRAME_PENDING";

/// RDP 会话对外推送的四类单活流通道，用于新附着替换旧任务及会话关闭时统一取消。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpStreamKind {
    /// 脏矩形画面推送流（`remote_rdp_attach`）。
    Frame,
    /// 远端 PCM 音频回流（`remote_rdp_audio_attach`）。
    Audio,
    /// 远端剪贴板文本回流（`remote_rdp_clipboard_attach`）。
    Clipboard,
    /// 远端光标位图/可见性推送流（`remote_rdp_pointer_attach`）。
    Pointer,
}

/// 一个画面窗口的订阅句柄。
struct FrameSub {
    /// 推送通道；容量满说明渲染追不上，按「丢帧 + 下次整屏」处理。
    tx: tokio::sync::mpsc::Sender<Arc<FrameUpdate>>,
    /// 下一帧需要整屏补齐：新建订阅或刚掉队时为 `true`。
    needs_full: bool,
}

/// 整屏合成缓冲与按需共享快照缓存。
///
/// 帧泵每帧只就地叠加脏矩形，不再每帧克隆整张 8 MB 画面；只有 `frame` / `peek_frame` /
/// `probe` / `subscribe` 或掉队订阅者真正需要整屏时才按需生成一次 `Arc<RdpFrame>` 并缓存，
/// 同一帧序号的连续读取仍共享同一份 `Arc` 缓冲。
struct CompositeSurface {
    /// 当前桌面宽度（像素）。
    width: u16,
    /// 当前桌面高度（像素）。
    height: u16,
    /// 当前整屏对应的帧序号。
    sequence: u64,
    /// 紧密排列的 RGBA8888 整屏缓冲。
    rgba: Vec<u8>,
    /// 针对当前 `sequence` 的整屏共享快照缓存；写入新脏矩形时清空。
    cached: Option<Arc<RdpFrame>>,
}

impl CompositeSurface {
    /// 用首帧尺寸初始化整屏缓冲并应用首批矩形。
    fn new(width: u16, height: u16, sequence: u64, rects: &[RectPayload]) -> Self {
        let stride = usize::from(width) * BYTES_PER_PIXEL;
        let mut surface = Self {
            width,
            height,
            sequence,
            rgba: vec![0u8; stride * usize::from(height)],
            cached: None,
        };
        for rect in rects {
            apply_rect(&mut surface.rgba, stride, width, height, rect);
        }
        surface
    }

    /// 把一批增量脏矩形叠加到整屏缓冲；返回分辨率是否发生变化。
    fn apply_update(
        &mut self,
        width: u16,
        height: u16,
        sequence: u64,
        rects: &[RectPayload],
    ) -> bool {
        let stride = usize::from(width) * BYTES_PER_PIXEL;
        let resized = self.width != width || self.height != height;
        if resized {
            self.width = width;
            self.height = height;
            self.rgba = vec![0u8; stride * usize::from(height)];
        }
        for rect in rects {
            apply_rect(&mut self.rgba, stride, width, height, rect);
        }
        self.sequence = sequence;
        self.cached = None;
        resized
    }

    /// 按需生成或复用当前整屏的共享 `Arc<RdpFrame>` 快照。
    fn snapshot(&mut self) -> Arc<RdpFrame> {
        Arc::clone(self.cached.get_or_insert_with(|| {
            Arc::new(RdpFrame {
                width: self.width,
                height: self.height,
                rgba: self.rgba.clone(),
                sequence: self.sequence,
            })
        }))
    }
}

/// 一条 RDP 会话在连接表里的全部状态。
///
/// `conn` 用 `Option` 是因为关闭时要把 `Arc` 取出来尝试独占（`Arc::try_unwrap`），
/// 之后不会再放回去。
struct RdpSlot {
    /// 目标主机（已去首尾空白），与 `port` 联合用于同主机去重（忽略 ASCII 大小写）与日志。
    host: String,
    /// 目标端口：同主机不同端口映射允许并存，去重必须按 `(host, port)` 匹配。
    port: u16,
    /// 登录用户名（已去首尾空白），用于同目标复用会话时校验账号一致。
    username: String,
    /// 连接句柄。std 锁只保护「取/换这个 `Arc`」，真正的读写发生在会话任务里。
    conn: Mutex<Option<Arc<RdpConnection>>>,
    /// 帧泵就地合成的整屏缓冲与按需共享快照缓存；命令层按需取 `Arc<RdpFrame>`。
    composite: Mutex<Option<CompositeSurface>>,
    /// 最近一次被前端取走的帧序号；与 `latest.sequence` 相同表示没有新帧。
    last_delivered: AtomicU64,
    /// 连接是否仍可用；对端断开、连续取帧失败或主动关闭都会置 `false`。
    alive: AtomicBool,
    /// 首次进入失效状态的 Unix 毫秒；`0` 表示从未失效。
    ///
    /// 只记第一次：帧泵连续报错会把 `alive` 反复置 `false`，若每次都刷新时间，
    /// 过期回收永远等不到。由 [`RdpRegistry::sweep_dead`] 据此判断宽限期。
    dead_at_ms: AtomicU64,
    /// 帧泵任务句柄；关闭与替换会话时用它 abort，避免孤儿任务继续读 socket。
    pump: Mutex<Option<JoinHandle<()>>>,
    /// 画面判定的基准帧：`probe(reset = true)` 时写入；随槽关闭一起丢弃。
    /// 与 `latest` 分开存，判定不能消费帧，否则前端轮询会丢画面。
    /// 与 `latest` 一样用 `Arc` 共享同一份帧缓冲：记基准只是再加一个引用。
    probe_baseline: Mutex<Option<Arc<RdpFrame>>>,
    /// 最新一次远端光标状态；由帧泵写入，供消费式 `pointer()` 与实时推送共用。
    pointer: Mutex<Option<RdpPointer>>,
    /// 光标状态实时广播槽；帧泵收到新光标时立即写入，驱动二进制 Channel 零轮询推送。
    pointer_tx: watch::Sender<Option<RdpPointer>>,
    /// 脏矩形推送订阅者；每个打开的画面窗口一个，通道满即丢帧不阻塞帧泵。
    ///
    /// 与 `latest` 并存：`latest` 给 AI / 轮询读整屏，订阅者拿增量矩形自己合成；
    /// 两者都是同一帧序号，前端按序号去重即可。
    subs: Mutex<Vec<FrameSub>>,
    /// 画面附着代次：新附着或关闭会话时递增，立刻通知旧任务退出。
    frame_gen: watch::Sender<u64>,
    /// 音频附着代次：防止切页签残留僵尸任务抢占单消费者音频队列。
    audio_gen: watch::Sender<u64>,
    /// 剪贴板附着代次：防止僵尸任务抢走远端文本并滞留 `Arc<RdpConnection>`。
    clipboard_gen: watch::Sender<u64>,
    /// 光标附着代次：新附着或关闭会话时递增，立刻结束旧推送任务。
    pointer_gen: watch::Sender<u64>,
}

/// 一次画面判定的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeOutcome {
    /// 本次比较所用基准帧的序号。
    pub baseline_sequence: u64,
    /// 当前最新帧的序号；与基准相同表示这一轮还没收到新帧。
    pub sequence: u64,
    /// 矩形内变化像素的占比，`0.0..=1.0`。
    pub changed_ratio: f32,
    /// 是否达到「画面已变化」的判定阈值。
    pub changed: bool,
}

/// 进程内 RDP 连接表。
///
/// 单用户本机工具：按会话 id 存取即可，不做多租户隔离，也不需要淘汰策略——
/// 会话关闭时由 [`RdpRegistry::close`] 显式移除。
pub struct RdpRegistry {
    /// 会话 id（即 `RemoteSessionId::get()`）到槽位的映射。
    ///
    /// 用 `BTreeMap` 而不是 `HashMap`：会话数量是个位数，有序表在排查日志时
    /// 能稳定按 id 输出，也不需要额外的排序步骤。
    slots: RwLock<BTreeMap<u64, Arc<RdpSlot>>>,
}

impl RdpRegistry {
    /// 建一张空表；不启动任何后台任务。
    pub fn new() -> Self {
        Self { slots: RwLock::new(BTreeMap::new()) }
    }

    /// 建连并登记会话，同时启动该会话的帧泵。
    ///
    /// 必须在多线程 Tokio 运行时内调用：帧泵用 `tokio::spawn`，建连走阻塞线程池
    /// （原因见 [`connect_on_blocking_pool`]）。建连失败时不写表，调用方拿到的错误与
    /// [`RdpConnection::connect`] 完全一致，便于命令层透传错误码。
    pub async fn open(&self, id: u64, options: RdpConnectOptions) -> Result<(), RdpError> {
        // 主机名、端口、用户名要在移交 `options` 之前留一份：同目标去重与账号校验靠它们。
        let host = options.host.trim().to_owned();
        let port = options.port;
        let username = options.username.trim().to_owned();
        let connection = connect_on_blocking_pool(id, options).await?;
        let slot = Arc::new(RdpSlot {
            host,
            port,
            username,
            conn: Mutex::new(Some(Arc::new(connection))),
            composite: Mutex::new(None),
            last_delivered: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            dead_at_ms: AtomicU64::new(0),
            pump: Mutex::new(None),
            probe_baseline: Mutex::new(None),
            pointer: Mutex::new(None),
            pointer_tx: watch::channel(None).0,
            subs: Mutex::new(Vec::new()),
            frame_gen: watch::channel(0).0,
            audio_gen: watch::channel(0).0,
            clipboard_gen: watch::channel(0).0,
            pointer_gen: watch::channel(0).0,
        });

        // 先把帧泵句柄装进槽，再把槽插入表：反过来的话 `close` 可能抢在
        // 「已插表、未装句柄」之间把槽移走，刚 spawn 的任务就没人 abort 了。
        let pump_slot = Arc::clone(&slot);
        let handle = tokio::spawn(async move {
            run_frame_pump(id, pump_slot).await;
        });
        {
            let mut pump = slot.pump.lock().unwrap_or_else(|poison| poison.into_inner());
            *pump = Some(handle);
        }

        let replaced = {
            let mut slots = self.slots.write().unwrap_or_else(|poison| poison.into_inner());
            slots.insert(id, Arc::clone(&slot))
        };
        if let Some(old) = replaced {
            // 同一 id 再次 open 属于调用方错误；旧连接要先停泵再丢弃，
            // 避免两个任务抢读同一个 socket 把帧序搞乱。
            retire_slot(&old);
            warn!(
                target: REMOTE_LOG_TARGET,
                session_id = id,
                "RDP 会话 id 重复，已用新连接替换旧连接"
            );
        }
        // 同一主机与端口只允许一条 RDP 会话（忽略主机 ASCII 大小写），不同端口映射允许并存。
        let duplicates = self.duplicate_session_ids(id, &slot.host, slot.port);
        for old_id in duplicates {
            match self.close(old_id).await {
                Ok(()) => warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = old_id,
                    replaced_by = id,
                    host = %slot.host,
                    port = slot.port,
                    "同主机端口旧 RDP 会话已被新连接替换"
                ),
                Err(error) => warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = old_id,
                    %error,
                    "同主机端口旧 RDP 会话关闭失败"
                ),
            }
        }
        info!(
            target: REMOTE_LOG_TARGET,
            session_id = id,
            host = %slot.host,
            port = slot.port,
            "RDP 会话已登记，帧泵启动"
        );
        Ok(())
    }

    /// 找出与指定 `(host, port)` 重复的旧会话 id（忽略主机 ASCII 大小写，排除 `exclude_id`）。
    fn duplicate_session_ids(&self, exclude_id: u64, host: &str, port: u16) -> Vec<u64> {
        let slots = self.slots.read().unwrap_or_else(|poison| poison.into_inner());
        slots
            .iter()
            .filter(|(other_id, other)| {
                **other_id != exclude_id
                    && other.port == port
                    && other.host.eq_ignore_ascii_case(host)
            })
            .map(|(other_id, _)| *other_id)
            .collect()
    }

    /// 判断已登记会话的登录用户名是否与给定用户名一致（Windows 账号忽略 ASCII 大小写）。
    pub fn matches_user(&self, id: u64, username: &str) -> bool {
        self.slot(id).is_some_and(|slot| slot.username.eq_ignore_ascii_case(username.trim()))
    }

    /// 取一帧「比上次更新」的画面；没有新帧返回 `None`。
    ///
    /// 去重在持锁期间完成：同一时刻多个轮询者只能有一个拿到该序号，
    /// 不会出现两个请求同时回同一帧的浪费。
    ///
    /// 返回共享引用而不是整帧：编码方（Tauri 命令 / AI 工具）只读像素，
    /// 同一序号连续读取复用同一份按需快照。
    pub fn frame(&self, id: u64) -> Option<Arc<RdpFrame>> {
        let slot = self.slot(id)?;
        let mut composite = slot.composite.lock().unwrap_or_else(|poison| poison.into_inner());
        let surface = composite.as_mut()?;
        if slot.last_delivered.load(Ordering::SeqCst) == surface.sequence {
            return None;
        }
        slot.last_delivered.store(surface.sequence, Ordering::SeqCst);
        Some(surface.snapshot())
    }

    /// 取走最新一次光标状态；没有新状态返回 `None`。
    pub fn pointer(&self, id: u64) -> Option<RdpPointer> {
        let slot = self.slot(id)?;
        slot.pointer.lock().unwrap_or_else(|poison| poison.into_inner()).take()
    }

    /// 订阅远端光标实时变化（零轮询推送）；会话不存在返回 `None`。
    pub fn subscribe_pointer(&self, id: u64) -> Option<watch::Receiver<Option<RdpPointer>>> {
        let slot = self.slot(id)?;
        Some(slot.pointer_tx.subscribe())
    }

    /// 订阅脏矩形推送；会话不存在时返回 `None`。
    ///
    /// 每个画面窗口持有自己的接收端。通道容量由调用方给（前端一般 8 帧）：
    /// 渲染追不上时旧帧被丢弃，帧泵绝不因某个慢消费者卡住整条会话。
    pub fn subscribe(
        &self,
        id: u64,
        capacity: usize,
    ) -> Option<tokio::sync::mpsc::Receiver<Arc<FrameUpdate>>> {
        let slot = self.slot(id)?;
        // 先取一次最新帧：新窗口挂上来时远端可能完全静止，若只等下一帧，
        // 画面会一直黑到用户碰一下鼠标为止。这里立刻补一张整屏，
        // 之后如果帧泵又推来更新的帧，前端按序号去重即可。
        let snapshot = snapshot_slot_frame(&slot).map(|frame| Arc::new(full_update(&frame)));
        let (tx, rx) = tokio::sync::mpsc::channel(capacity.max(1));
        // 快照能塞进通道就把 needs_full 清掉，避免同一帧被整屏再发一次；
        // 通道容量至少为 1，容量为 0 的情况已经在上面的 `max(1)` 排除。
        let seeded = match &snapshot {
            Some(update) => tx.try_send(Arc::clone(update)).is_ok(),
            None => false,
        };
        slot.subs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(FrameSub { tx, needs_full: !seeded });
        Some(rx)
    }

    /// 为指定通道开启新一轮单活附着，立即取消同一会话该通道上先前残留的后台任务。
    ///
    /// 返回的 `watch::Receiver<u64>` 已对齐到当前代次；一旦有更新的附着覆盖或会话关闭，
    /// `changed().await` 立刻就绪，调用方在 `select!` 中退出即可释放通道与连接引用。
    pub fn begin_stream_attach(
        &self,
        id: u64,
        kind: RdpStreamKind,
    ) -> Option<watch::Receiver<u64>> {
        let slot = self.slot(id)?;
        let tx = match kind {
            RdpStreamKind::Frame => &slot.frame_gen,
            RdpStreamKind::Audio => &slot.audio_gen,
            RdpStreamKind::Clipboard => &slot.clipboard_gen,
            RdpStreamKind::Pointer => &slot.pointer_gen,
        };
        tx.send_modify(|generation| *generation = generation.wrapping_add(1));
        Some(tx.subscribe())
    }

    /// 只读最新帧，不改 `last_delivered`：给画面判定和只读观察用。
    ///
    /// 与 [`RdpRegistry::frame`] 的区别是「不消费」：连续调用拿到同一序号，
    /// 之后 `frame` 仍能把这一帧交给前端。
    ///
    /// 返回 `Arc` 共享帧：同一序号命中缓存后只复制引用计数，不重复拷贝像素缓冲。
    pub fn peek_frame(&self, id: u64) -> Option<Arc<RdpFrame>> {
        let slot = self.slot(id)?;
        snapshot_slot_frame(&slot)
    }

    /// 画面变化判定：把当前帧与基准帧比对，返回矩形内的变化像素占比。
    ///
    /// - `reset = true`：把当前帧记为基准，本次返回 `changed = false`；
    /// - `reset = false`：与已有基准比较；还没有基准时按「记基准」处理（同样 `changed = false`）；
    /// - 会话存在但还没收到第一帧：返回 [`RDP_FRAME_PENDING`]，调用方应当轮询重试；
    /// - 会话不存在：返回 `RDP_CLOSED`。
    ///
    /// 两帧尺寸不同直接判「变了」：远端改了分辨率，屏幕内容必然整体重排。
    pub fn probe(
        &self,
        id: u64,
        reset: bool,
        rect: Option<(u16, u16, u16, u16)>,
    ) -> Result<ProbeOutcome, RdpError> {
        let slot =
            self.slot(id).ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话不存在或已关闭"))?;
        // 只在短锁里取按需快照并立刻放锁，逐像素比对在锁外完成。
        let latest = snapshot_slot_frame(&slot)
            .ok_or_else(|| RdpError::new(RDP_FRAME_PENDING, "RDP 会话还没有收到第一帧"))?;
        let sequence = latest.sequence;
        if reset {
            // 记基准：本次不判变化，下一步再比。
            let mut baseline_guard =
                slot.probe_baseline.lock().unwrap_or_else(|poison| poison.into_inner());
            *baseline_guard = Some(latest);
            return Ok(ProbeOutcome {
                baseline_sequence: sequence,
                sequence,
                changed_ratio: 0.0,
                changed: false,
            });
        }
        let baseline = {
            let baseline_guard =
                slot.probe_baseline.lock().unwrap_or_else(|poison| poison.into_inner());
            baseline_guard.clone()
        };
        let Some(baseline) = baseline else {
            // 还没有基准（首次判定或基准被关闭清空）：把当前帧记为基准，本次按「没变化」返回。
            let mut baseline_guard =
                slot.probe_baseline.lock().unwrap_or_else(|poison| poison.into_inner());
            *baseline_guard = Some(latest);
            return Ok(ProbeOutcome {
                baseline_sequence: sequence,
                sequence,
                changed_ratio: 0.0,
                changed: false,
            });
        };
        let baseline_sequence = baseline.sequence;
        let (changed_ratio, changed) =
            if baseline.width != latest.width || baseline.height != latest.height {
                // 远端换分辨率：整屏重排，逐像素比较没有意义，直接算可见变化。
                (1.0_f32, true)
            } else {
                match crate::remote::rdp::diff::changed_ratio(&baseline, &latest, rect) {
                    Ok(ratio) => (ratio, ratio >= CHANGED_RATIO_THRESHOLD),
                    Err(error) => {
                        // 帧缓冲区损坏时不能当成「没变化」，否则 AI 会一直空等；
                        // 也不能当成「变了」，否则会把坏帧判成功。直接报协议错误。
                        return Err(RdpError::new(
                            RDP_PROTOCOL_ERROR,
                            format!("画面判定失败：{error}"),
                        ));
                    }
                }
            };
        Ok(ProbeOutcome { baseline_sequence, sequence, changed_ratio, changed })
    }

    /// 提交一批键鼠事件；会话不存在或已关闭返回 `RDP_CLOSED`。
    ///
    /// 先在短锁里 clone 出 `Arc` 再放锁：`send_input` 内部会 await 命令通道，
    /// 持着 std 锁等异步会把帧泵一起堵死。
    pub async fn input(&self, id: u64, events: Vec<RdpInputEvent>) -> Result<(), RdpError> {
        let connection = self.connection(id)?;
        connection.send_input(&events).await
    }

    /// 请求远端桌面改成指定尺寸；尺寸夹取由 `RdpConnection` 内部统一处理。
    pub async fn resize(&self, id: u64, width: u16, height: u16) -> Result<(), RdpError> {
        let connection = self.connection(id)?;
        connection.resize(width, height).await
    }

    /// 取一次远端剪贴板载荷（文本或文件）；超时返回 `None`（与帧泵同一套语义）。
    pub async fn next_clipboard(
        &self,
        id: u64,
        timeout: std::time::Duration,
    ) -> Result<Option<super::rdp::RdpClipboardPayload>, RdpError> {
        let connection = self.connection(id)?;
        connection.next_clipboard(timeout).await
    }

    /// 把本地剪贴板文本交给远端。
    pub async fn clipboard(&self, id: u64, text: String) -> Result<(), RdpError> {
        let connection = self.connection(id)?;
        connection.set_clipboard(text).await
    }

    /// 把本地剪贴板文件路径列表交给远端。
    pub async fn clipboard_files(&self, id: u64, paths: Vec<String>) -> Result<(), RdpError> {
        let connection = self.connection(id)?;
        connection.set_clipboard_files(paths).await
    }

    /// 取一块远端播放 PCM；超时返回 `None`（与帧泵同一套语义）。
    pub async fn next_audio(
        &self,
        id: u64,
        timeout: std::time::Duration,
    ) -> Result<Option<Vec<u8>>, RdpError> {
        let connection = self.connection(id)?;
        connection.next_audio(timeout).await
    }

    /// 关闭并移除会话；会话本来就不在表里时返回 `Ok(())`（幂等）。
    ///
    /// 顺序是「移表 → 停泵 → 关连接」：先移表可以让后续轮询立刻拿不到会话，
    /// 先停泵则能保证关连接时没有第二个任务在读写同一个 socket。
    pub async fn close(&self, id: u64) -> Result<(), RdpError> {
        let removed = {
            let mut slots = self.slots.write().unwrap_or_else(|poison| poison.into_inner());
            slots.remove(&id)
        };
        let Some(slot) = removed else {
            return Ok(());
        };

        // 先把存活标记落下并取消全部流附着任务，再等帧泵退出：
        // 这样音频/剪贴板附着任务立刻从 select! 退出并放下 Arc<RdpConnection>，
        // 后续 Arc::try_unwrap 才能走优雅关闭路径。
        mark_dead(&slot);
        cancel_stream_attachments(&slot);
        tokio::task::yield_now().await;
        let pump = slot.pump.lock().unwrap_or_else(|poison| poison.into_inner()).take();
        // 用 let 链合并两层判断：pump 为空（帧泵早已退出）与超时都只是「不需要再等」。
        if let Some(mut handle) = pump
            && tokio::time::timeout(PUMP_JOIN_TIMEOUT, &mut handle).await.is_err()
        {
            handle.abort();
        }

        let connection = slot.conn.lock().unwrap_or_else(|poison| poison.into_inner()).take();
        let Some(connection) = connection else {
            return Ok(());
        };
        // 帧泵已退出，正常路径下引用计数应回到 1；并发输入临时 clone 过的话
        // 只能退化为异步关闭——不能为了等引用归零把命令线程挂住。
        match Arc::try_unwrap(connection) {
            Ok(connection) => connection.close().await,
            Err(shared) => {
                shared.request_close();
                warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = id,
                    "RDP 连接仍被其他任务持有，已请求异步关闭"
                );
                Ok(())
            }
        }
    }

    /// 回收失效超过 `retention` 的槽位，返回本次回收数量。
    ///
    /// 传输层断线后没人会替注册表删槽：帧泵只把自己标死，元数据表对账也只能
    /// 把会话标 `Failed`。这里由读侧顺手清扫，避免进程长期运行时死槽位
    /// 连同 `Arc<RdpConnection>`、1 帧 RGBA 缓冲一直占着内存。
    /// 宽限期与终态会话一致，确保前端至少能看到一次「已断开」。
    pub fn sweep_dead(&self, retention: Duration) -> usize {
        let now = now_unix_millis();
        let retention_ms = retention.as_millis() as u64;
        let expired: Vec<(u64, Arc<RdpSlot>)> = {
            let mut slots = self.slots.write().unwrap_or_else(|poison| poison.into_inner());
            let ids: Vec<u64> = slots
                .iter()
                .filter(|(_, slot)| {
                    if slot.alive.load(Ordering::SeqCst) {
                        return false;
                    }
                    let dead_at = slot.dead_at_ms.load(Ordering::SeqCst);
                    // 没有时间戳说明是构造时就被标死的测试槽，按已过期处理。
                    dead_at == 0 || now.saturating_sub(dead_at) >= retention_ms
                })
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter().filter_map(|id| slots.remove(&id).map(|slot| (id, slot))).collect()
        };

        let swept = expired.len();
        for (id, slot) in expired {
            // 帧泵理应已自行退出；这里再兜一刀，防止异常路径留下孤儿任务。
            retire_slot(&slot);
            info!(target: REMOTE_LOG_TARGET, session_id = id, "回收失效 RDP 会话槽位");
        }
        swept
    }

    /// 会话是否仍可用；不存在或已失效都返回 `false`。
    pub fn is_alive(&self, id: u64) -> bool {
        self.slot(id).is_some_and(|slot| slot.alive.load(Ordering::SeqCst))
    }

    /// 按 id 取槽位的共享句柄；不存在返回 `None`。
    fn slot(&self, id: u64) -> Option<Arc<RdpSlot>> {
        let slots = self.slots.read().unwrap_or_else(|poison| poison.into_inner());
        slots.get(&id).cloned()
    }

    /// 短锁取连接句柄；会话不存在或已关闭返回 `RDP_CLOSED`。
    fn connection(&self, id: u64) -> Result<Arc<RdpConnection>, RdpError> {
        let slot =
            self.slot(id).ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话不存在或已关闭"))?;
        let guard = slot.conn.lock().unwrap_or_else(|poison| poison.into_inner());
        guard.as_ref().map(Arc::clone).ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话已关闭"))
    }
}

/// 在阻塞线程池里驱动一次 RDP 建连，拿到可用的 [RdpConnection]。
///
/// 为什么不直接 `.await`：ironrdp-async 0.12 的 CredSSP 握手用 `#[instrument]`
/// 包了一个捕获 `&dyn PduHint` 的异步闭包，编译期会把整条建连 future 判成
/// 「`Send` 不是对所有生命周期都成立」。这条 future 一旦进入
/// `#[tauri::command] remote_open`（Tauri 要求命令 future 是 `Send`），整个
/// master 就编不过。
///
/// `Handle::block_on` 不要求 future 是 `Send`，而 `spawn_blocking` 只要求闭包
/// 本身 `Send`（参数全是所有权字符串，天然满足）。socket 仍然注册在本进程的
/// 主多线程运行时上，所以后续收帧、输入照常在主运行时里跑。
///
/// 前提：主运行时必须是多线程（Tauri `async_runtime` 即如此）。若将来在
/// `current_thread` 运行时里调用，`block_on` 无法驱动 IO/定时器，会挂住。
async fn connect_on_blocking_pool(
    session_id: u64,
    options: RdpConnectOptions,
) -> Result<RdpConnection, RdpError> {
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        handle.block_on(RdpConnection::connect(session_id, options))
    })
    .await
    .map_err(|error| RdpError::new(RDP_IO_ERROR, format!("RDP 建连任务异常退出：{error}")))?
}
impl Default for RdpRegistry {
    /// 与 [`RdpRegistry::new`] 等价，方便在结构体里用 `Default` 初始化。
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RdpRegistry {
    /// 进程退出或 Core 重建时统一停泵：帧泵持有 `Arc<RdpSlot>`，
    /// 不 abort 的话任务会继续跑并占着 socket。
    fn drop(&mut self) {
        let slots = self.slots.get_mut().unwrap_or_else(|poison| poison.into_inner());
        for slot in slots.values() {
            retire_slot(slot);
        }
    }
}

/// 标记槽位失效并记下首次失效时刻；重复调用不刷新时间。
///
/// 用 `compare_exchange` 而不是先读后写：帧泵与 `close` 可能同时置死，
/// 必须保证只有第一个到达者写入时间戳。
fn mark_dead(slot: &RdpSlot) {
    slot.alive.store(false, Ordering::SeqCst);
    let now = now_unix_millis();
    let _ = slot.dead_at_ms.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst);
}

/// 当前 Unix 毫秒时间戳；系统时钟早于 1970 时退化为 0，不 panic。
fn now_unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// 递增三类流附着代次，通知全部挂在该槽位上的 Tauri Channel 转发任务立即退出。
fn cancel_stream_attachments(slot: &RdpSlot) {
    slot.frame_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
    slot.audio_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
    slot.clipboard_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
    slot.pointer_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
}

/// 停掉一个槽位的帧泵并标记失效；不关闭连接（连接随 `RdpConnection` 的 Drop 释放）。
fn retire_slot(slot: &RdpSlot) {
    mark_dead(slot);
    cancel_stream_attachments(slot);
    // 关掉所有订阅端：前端画面窗口据此立刻停止等待，不必等下一个超时窗口。
    slot.subs.lock().unwrap_or_else(|poison| poison.into_inner()).clear();
    let handle = slot.pump.lock().unwrap_or_else(|poison| poison.into_inner()).take();
    if let Some(handle) = handle {
        handle.abort();
    }
}

/// 从槽位按需取当前整屏共享快照（短锁内复用或生成缓存）。
fn snapshot_slot_frame(slot: &RdpSlot) -> Option<Arc<RdpFrame>> {
    let mut composite = slot.composite.lock().unwrap_or_else(|poison| poison.into_inner());
    composite.as_mut().map(CompositeSurface::snapshot)
}

/// 把一块矩形叠加到整屏 RGBA 缓冲上；越界部分裁掉，非 RGBA 负载整块跳过。
///
/// 源行步长必须按原始矩形宽度 `rect.w * 4` 计算，不能用裁切后的拷贝宽度，
/// 否则矩形右侧越界裁切时每一行都会错位斜切。
fn apply_rect(buffer: &mut [u8], stride: usize, width: u16, height: u16, rect: &RectPayload) {
    if rect.format != RectFormat::Rgba {
        return;
    }
    let right = rect.x.saturating_add(rect.w).min(width);
    let bottom = rect.y.saturating_add(rect.h).min(height);
    if right <= rect.x || bottom <= rect.y {
        return;
    }
    let src_stride = usize::from(rect.w) * BYTES_PER_PIXEL;
    let copy_bytes = usize::from(right - rect.x) * BYTES_PER_PIXEL;
    for row in 0..usize::from(bottom - rect.y) {
        let src = row * src_stride;
        let Some(slice) = rect.payload.get(src..src + copy_bytes) else {
            // 负载残缺时整块放弃，别把错位数据糊到画面上。
            return;
        };
        let dst = (usize::from(rect.y) + row) * stride + usize::from(rect.x) * BYTES_PER_PIXEL;
        buffer[dst..dst + copy_bytes].copy_from_slice(slice);
    }
}

/// 用整屏缓冲造一帧「全量」增量：只在订阅者掉队或分辨率变化时才发。
fn full_update(frame: &RdpFrame) -> FrameUpdate {
    FrameUpdate {
        width: frame.width,
        height: frame.height,
        sequence: frame.sequence,
        damage: DirtyArea::full(frame.width, frame.height),
        rects: vec![RectPayload {
            x: 0,
            y: 0,
            w: frame.width,
            h: frame.height,
            format: RectFormat::Rgba,
            payload: frame.rgba.clone(),
        }],
    }
}

/// 把增量推给所有订阅者：只有存在 `needs_full` 订阅者时才按需生成整屏快照，
/// 常规增量帧推送全程零整屏克隆。
fn publish_frame(slot: &RdpSlot, partial: &Arc<FrameUpdate>, resized: bool) {
    use tokio::sync::mpsc::error::TrySendError;

    let any_needs_full = {
        let mut subs = slot.subs.lock().unwrap_or_else(|poison| poison.into_inner());
        if resized {
            for sub in subs.iter_mut() {
                sub.needs_full = true;
            }
        }
        subs.iter().any(|sub| sub.needs_full)
    };
    let full_message = if any_needs_full {
        snapshot_slot_frame(slot).map(|frame| Arc::new(full_update(&frame)))
    } else {
        None
    };

    let mut subs = slot.subs.lock().unwrap_or_else(|poison| poison.into_inner());
    subs.retain_mut(|sub| {
        let message = if sub.needs_full {
            match &full_message {
                Some(full) => Arc::clone(full),
                None => return true,
            }
        } else {
            Arc::clone(partial)
        };
        match sub.tx.try_send(message) {
            Ok(()) => {
                sub.needs_full = false;
                true
            }
            Err(TrySendError::Full(_)) => {
                // 掉队一帧就会缺块，下一次必须整屏补齐。
                sub.needs_full = true;
                true
            }
            Err(TrySendError::Closed(_)) => false,
        }
    });
}

/// 帧泵主循环：并行等待画面帧与远端光标事件，就地合成脏矩形并推送订阅者。
///
/// 与旧实现相比有两项性能改进：
/// 1. 用 `select!` 等待 `next_frame` 与 `wait_pointer`，再用非阻塞 `try_next_pointer` 排空，
///    彻底消除每帧 1 ms（Windows 定时精度下常睡 15.6 ms）的空睡开销；
/// 2. 脏矩形直接叠加到槽内 `CompositeSurface`，常态下不再每帧克隆 8 MB 整屏。
async fn run_frame_pump(id: u64, slot: Arc<RdpSlot>) {
    let mut consecutive_errors: u32 = 0;
    let mut last_error_code: Option<&'static str> = None;
    let mut frames_in_window: u32 = 0;
    let mut fps_window_start = Instant::now();
    let mut pointer_closed = false;

    loop {
        if !slot.alive.load(Ordering::SeqCst) {
            break;
        }
        let connection = {
            let guard = slot.conn.lock().unwrap_or_else(|poison| poison.into_inner());
            match guard.as_ref() {
                Some(connection) => Arc::clone(connection),
                None => break,
            }
        };

        enum PumpEvent {
            Frame(Result<Option<FrameUpdate>, RdpError>),
            Pointer(Result<RdpPointer, RdpError>),
        }

        let event = tokio::select! {
            frame_res = connection.next_frame(FRAME_WAIT_TIMEOUT) => PumpEvent::Frame(frame_res),
            pointer_res = connection.wait_pointer(), if !pointer_closed => PumpEvent::Pointer(pointer_res),
        };

        match event {
            PumpEvent::Frame(Ok(Some(update))) => {
                consecutive_errors = 0;
                frames_in_window = frames_in_window.saturating_add(1);
                let FrameUpdate { width, height, sequence, damage, rects } = update;
                let resized = {
                    let mut composite =
                        slot.composite.lock().unwrap_or_else(|poison| poison.into_inner());
                    match composite.as_mut() {
                        Some(surface) => surface.apply_update(width, height, sequence, &rects),
                        None => {
                            *composite =
                                Some(CompositeSurface::new(width, height, sequence, &rects));
                            true
                        }
                    }
                };
                let partial = Arc::new(FrameUpdate { width, height, sequence, damage, rects });
                publish_frame(&slot, &partial, resized);

                // 顺手非阻塞排空已到队列的指针事件，避免高帧率下光标更新滞后，且零睡眠开销。
                while !pointer_closed {
                    match connection.try_next_pointer() {
                        Ok(Some(pointer)) => {
                            let _ = slot.pointer_tx.send_replace(Some(pointer.clone()));
                            *slot.pointer.lock().unwrap_or_else(|poison| poison.into_inner()) =
                                Some(pointer);
                        }
                        Ok(None) => break,
                        Err(_) => {
                            pointer_closed = true;
                            break;
                        }
                    }
                }
            }
            PumpEvent::Frame(Ok(None)) => {
                // 超时窗口内无新帧：桌面静止的常态，不计入错误、不算断线。
            }
            PumpEvent::Frame(Err(error)) => {
                if error.code() == RDP_CLOSED {
                    mark_dead(&slot);
                    info!(target: REMOTE_LOG_TARGET, session_id = id, "RDP 连接已断开，帧泵停止");
                    break;
                }
                consecutive_errors = consecutive_errors.saturating_add(1);
                last_error_code = Some(error.code());
                warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = id,
                    code = error.code(),
                    %error,
                    "RDP 取帧失败"
                );
            }
            PumpEvent::Pointer(Ok(pointer)) => {
                let _ = slot.pointer_tx.send_replace(Some(pointer.clone()));
                *slot.pointer.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(pointer);
            }
            PumpEvent::Pointer(Err(_)) => {
                // 指针通道关闭不立刻判死：等下一次帧通道返回 RDP_CLOSED 统一收尾。
                pointer_closed = true;
            }
        }

        if frames_in_window > 0 && fps_window_start.elapsed() >= FPS_REPORT_INTERVAL {
            info!(
                target: REMOTE_LOG_TARGET,
                session_id = id,
                host = %slot.host,
                fps = frames_in_window,
                "RDP 帧率"
            );
            frames_in_window = 0;
            fps_window_start = Instant::now();
        }
        if consecutive_errors >= FRAME_PUMP_MAX_ERRORS {
            mark_dead(&slot);
            error!(
                target: REMOTE_LOG_TARGET,
                session_id = id,
                consecutive_errors,
                last_error_code = last_error_code.unwrap_or("-"),
                "RDP 帧泵连续出错达到上限，停止该会话"
            );
            break;
        }
    }
    slot.subs.lock().unwrap_or_else(|poison| poison.into_inner()).clear();
    info!(target: REMOTE_LOG_TARGET, session_id = id, "RDP 帧泵已退出");
}
#[cfg(test)]
impl RdpSlot {
    /// 造一个不连网的槽：只用于验证去重与生命周期，不参与真实传输。
    fn for_test() -> Self {
        Self::for_test_target("", 3389, "")
    }

    /// 造一个带主机/端口/用户名的离线测试槽。
    fn for_test_target(host: &str, port: u16, username: &str) -> Self {
        Self {
            host: host.to_owned(),
            port,
            username: username.to_owned(),
            conn: Mutex::new(None),
            composite: Mutex::new(None),
            last_delivered: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            dead_at_ms: AtomicU64::new(0),
            pump: Mutex::new(None),
            probe_baseline: Mutex::new(None),
            pointer: Mutex::new(None),
            pointer_tx: watch::channel(None).0,
            subs: Mutex::new(Vec::new()),
            frame_gen: watch::channel(0).0,
            audio_gen: watch::channel(0).0,
            clipboard_gen: watch::channel(0).0,
            pointer_gen: watch::channel(0).0,
        }
    }

    /// 测试辅助：把一帧完整快照写入槽位的合成缓冲。
    fn set_frame_for_test(&self, frame: RdpFrame) {
        let surface = CompositeSurface {
            width: frame.width,
            height: frame.height,
            sequence: frame.sequence,
            rgba: frame.rgba,
            cached: None,
        };
        *self.composite.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(surface);
    }
}

#[cfg(test)]
impl RdpRegistry {
    /// 直接塞一个槽，绕过 `open` 的建连；只给本文件单测用。
    fn insert_for_test(&self, id: u64, slot: Arc<RdpSlot>) {
        let mut slots = self.slots.write().unwrap_or_else(|poison| poison.into_inner());
        slots.insert(id, slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::rdp::frame::BYTES_PER_PIXEL;

    #[test]
    fn frame_returns_each_sequence_once() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        let first = RdpFrame::new(1, 1, vec![0u8; BYTES_PER_PIXEL], 1).expect("长度正确");
        slot.set_frame_for_test(first);
        registry.insert_for_test(7, Arc::clone(&slot));

        assert_eq!(registry.frame(7).expect("首帧应返回").sequence, 1);
        assert!(registry.frame(7).is_none(), "同一序号第二次取应为无新帧");

        let second = RdpFrame::new(1, 1, vec![9u8; BYTES_PER_PIXEL], 2).expect("长度正确");
        slot.set_frame_for_test(second);
        assert_eq!(registry.frame(7).expect("新序号应返回").sequence, 2);
    }

    #[test]
    fn sweep_dead_removes_only_expired_slots() {
        let registry = RdpRegistry::new();
        let dead = Arc::new(RdpSlot::for_test());
        let alive = Arc::new(RdpSlot::for_test());
        registry.insert_for_test(1, Arc::clone(&dead));
        registry.insert_for_test(2, Arc::clone(&alive));

        mark_dead(&dead);
        // 刚死的槽位还在宽限期内，不能被回收，前端要能看到「已断开」。
        assert_eq!(registry.sweep_dead(Duration::from_secs(30)), 0);
        assert!(!registry.is_alive(1));

        // 手工把失效时间往前拨，模拟超过宽限期。
        dead.dead_at_ms.store(now_unix_millis().saturating_sub(31_000), Ordering::SeqCst);
        assert_eq!(registry.sweep_dead(Duration::from_secs(30)), 1);
        assert!(registry.frame(1).is_none(), "被回收的槽位不应还能取帧");
        assert!(registry.is_alive(2), "存活槽位不受影响");
        assert_eq!(registry.sweep_dead(Duration::from_secs(30)), 0, "重复清扫无副作用");
    }

    #[tokio::test]
    async fn close_unknown_session_is_idempotent() {
        let registry = RdpRegistry::new();
        assert!(registry.close(42).await.is_ok());
        assert!(registry.close(42).await.is_ok());
        assert!(!registry.is_alive(42));
        assert!(registry.frame(42).is_none());
    }

    /// 造一帧纯色 4x4 画面，长度严格正确。
    fn solid_frame(value: u8, sequence: u64) -> RdpFrame {
        RdpFrame::new(4, 4, vec![value; 16 * BYTES_PER_PIXEL], sequence).expect("长度正确")
    }

    #[test]
    fn peek_frame_does_not_consume() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        slot.set_frame_for_test(solid_frame(1, 1));
        registry.insert_for_test(9, slot);

        assert_eq!(registry.peek_frame(9).expect("应读到帧").sequence, 1);
        assert_eq!(registry.peek_frame(9).expect("应读到帧").sequence, 1, "peek 不消费");
        assert_eq!(registry.frame(9).expect("前端仍应能取走").sequence, 1);
        assert!(registry.frame(9).is_none(), "取走后同一序号不再返回");
        assert!(registry.peek_frame(404).is_none(), "未知会话 peek 返回 None");
    }

    /// 共享语义：peek 与 frame 拿到的是同一份像素缓冲，不是两份 8 MB 拷贝。
    ///
    /// 这是本次 `Arc` 改造的核心保证：读取方只读不写，没必要各自持有一份数据。
    #[test]
    fn peek_and_frame_share_same_buffer() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        slot.set_frame_for_test(solid_frame(7, 3));
        registry.insert_for_test(15, slot);

        let peeked = registry.peek_frame(15).expect("peek 应读到帧");
        let delivered = registry.frame(15).expect("frame 应交付同一帧");
        assert!(Arc::ptr_eq(&peeked, &delivered), "两路读取应共享同一份像素缓冲");
        assert_eq!(delivered.sequence, 3);
    }

    #[test]
    fn probe_reset_then_compare() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        slot.set_frame_for_test(solid_frame(0, 1));
        registry.insert_for_test(11, Arc::clone(&slot));

        let first = registry.probe(11, true, None).expect("有帧即可判定");
        assert!(!first.changed);
        assert_eq!(first.baseline_sequence, 1);

        let same = registry.probe(11, false, None).expect("基准已存在");
        assert!(!same.changed, "同一帧不应判为变化");
        assert_eq!(same.changed_ratio, 0.0);

        slot.set_frame_for_test(solid_frame(255, 2));
        let changed = registry.probe(11, false, None).expect("基准已存在");
        assert!(changed.changed, "整帧变色应判为变化");
        assert_eq!(changed.changed_ratio, 1.0);
        assert_eq!(changed.sequence, 2);
    }

    #[test]
    fn pointer_taken_once() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        *slot.pointer.lock().unwrap_or_else(|poison| poison.into_inner()) =
            Some(RdpPointer::position(320, 240));
        registry.insert_for_test(21, slot);

        let pointer = registry.pointer(21).expect("应取到光标状态");
        assert_eq!(pointer.x, 320);
        assert_eq!(pointer.y, 240);
        assert!(registry.pointer(21).is_none(), "同一状态不应重复返回");
        assert!(registry.pointer(404).is_none(), "未知会话返回 None");
    }

    #[test]
    fn probe_without_first_frame_is_pending() {
        let registry = RdpRegistry::new();
        registry.insert_for_test(12, Arc::new(RdpSlot::for_test()));
        let error = registry.probe(12, false, None).expect_err("无帧应报等待");
        assert_eq!(error.code(), RDP_FRAME_PENDING);
    }

    #[test]
    fn probe_unknown_session_is_closed() {
        let registry = RdpRegistry::new();
        let error = registry.probe(13, true, None).expect_err("会话不存在");
        assert_eq!(error.code(), RDP_CLOSED);
    }

    /// 远端停在静止桌面时，新窗口也必须立刻看到画面。
    ///
    /// 回归点：早期 `subscribe` 只把 `needs_full` 置真、不主动推帧，
    /// 后续没有新帧就永远黑屏，直到用户碰鼠标触发一次重绘。
    #[tokio::test]
    async fn subscribe_seeds_latest_frame_without_waiting_for_next() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        slot.set_frame_for_test(solid_frame(5, 9));
        registry.insert_for_test(31, Arc::clone(&slot));

        let mut receiver = registry.subscribe(31, 4).expect("会话存在应能订阅");
        let update = receiver.try_recv().expect("订阅后应立刻拿到当前整屏");
        assert_eq!(update.sequence, 9);
        assert_eq!(update.rects.len(), 1, "快照必须是整屏单矩形");
        let rect = &update.rects[0];
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (0, 0, 4, 4));
        assert_eq!(rect.payload.len(), 16 * BYTES_PER_PIXEL);
        assert!(receiver.try_recv().is_err(), "同一帧不该立刻重复推");

        // 快照之后帧泵再推新帧：订阅者按序号去重，依旧只收到一次。
        let newer = solid_frame(6, 10);
        let partial = Arc::new(FrameUpdate {
            width: 4,
            height: 4,
            sequence: 10,
            damage: DirtyArea::full(4, 4),
            rects: vec![RectPayload {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
                format: RectFormat::Rgba,
                payload: newer.rgba.clone(),
            }],
        });
        slot.set_frame_for_test(newer);
        publish_frame(&slot, &partial, false);
        let next = receiver.try_recv().expect("应收到新帧");
        assert_eq!(next.sequence, 10);
        assert_eq!(next.rects.len(), 1, "首帧已被快照消费，后续应推增量");
    }

    #[test]
    fn subscribe_without_any_frame_waits_for_pump() {
        let registry = RdpRegistry::new();
        registry.insert_for_test(32, Arc::new(RdpSlot::for_test()));
        let mut receiver = registry.subscribe(32, 2).expect("会话存在应能订阅");
        assert!(receiver.try_recv().is_err(), "还没有帧时不应凭空造一张");
    }

    #[test]
    fn apply_rect_uses_source_width_stride_when_right_edge_clipped() {
        // 4x2 桌面，贴一个起点 x=2、宽 w=4、高 h=2 的矩形（右侧越界 2 像素）。
        // 源矩形第 0 行像素值为 10,11,12,13，第 1 行像素值为 20,21,22,23；
        // 裁切后目标 (2,0)=10,(3,0)=11,(2,1)=20,(3,1)=21，不能错把 (2,1) 写成 12。
        let mut buffer = vec![0u8; 4 * 2 * BYTES_PER_PIXEL];
        let mut payload = Vec::new();
        for val in [10u8, 11, 12, 13, 20, 21, 22, 23] {
            payload.extend_from_slice(&[val, val, val, 255]);
        }
        let rect = RectPayload { x: 2, y: 0, w: 4, h: 2, format: RectFormat::Rgba, payload };
        apply_rect(&mut buffer, 4 * BYTES_PER_PIXEL, 4, 2, &rect);

        let pixel = |x: usize, y: usize| buffer[(y * 4 + x) * BYTES_PER_PIXEL];
        assert_eq!(pixel(2, 0), 10);
        assert_eq!(pixel(3, 0), 11);
        assert_eq!(pixel(2, 1), 20, "第 2 行必须按源步长跳到下一行，不能斜切");
        assert_eq!(pixel(3, 1), 21);
    }

    #[test]
    fn duplicate_session_ids_respect_port_and_ascii_case() {
        let registry = RdpRegistry::new();
        registry.insert_for_test(1, Arc::new(RdpSlot::for_test_target("WIN-HOST", 3389, "Admin")));
        registry.insert_for_test(2, Arc::new(RdpSlot::for_test_target("win-host", 13389, "Admin")));
        registry.insert_for_test(3, Arc::new(RdpSlot::for_test_target("win-host", 3389, "Guest")));

        assert_eq!(
            registry.duplicate_session_ids(3, "win-host", 3389),
            vec![1],
            "同主机不同端口不得互踢，大小写不同的同主机同端口必须命中"
        );
        assert!(registry.matches_user(1, "admin"), "用户名比对忽略 ASCII 大小写");
        assert!(!registry.matches_user(1, "guest"), "不同用户名不得误判一致");
    }

    #[tokio::test]
    async fn begin_stream_attach_cancels_previous_and_close_cancels_all() {
        let registry = RdpRegistry::new();
        registry.insert_for_test(40, Arc::new(RdpSlot::for_test()));

        let frame1 =
            registry.begin_stream_attach(40, RdpStreamKind::Frame).expect("首次画面附着应成功");
        let mut audio1 =
            registry.begin_stream_attach(40, RdpStreamKind::Audio).expect("首次音频附着应成功");
        let mut clip1 = registry
            .begin_stream_attach(40, RdpStreamKind::Clipboard)
            .expect("首次剪贴板附着应成功");

        // 同类通道再次附着：旧画面附着立刻收到取消信号，音频与剪贴板不受影响。
        let mut frame2 =
            registry.begin_stream_attach(40, RdpStreamKind::Frame).expect("二次画面附着应成功");
        assert!(frame1.has_changed().unwrap_or(false), "旧画面附着必须被新附着立即取消");
        assert!(!frame2.has_changed().unwrap_or(true), "新画面附着初始不应触发取消");
        assert!(!audio1.has_changed().unwrap_or(true), "音频附着不应受画面重挂影响");
        assert!(!clip1.has_changed().unwrap_or(true), "剪贴板附着不应受画面重挂影响");

        // 关闭会话：全部仍存活的附着任务立即收到取消通知。
        registry.close(40).await.expect("关闭测试槽应成功");
        assert!(frame2.changed().await.is_ok() || frame2.has_changed().is_err());
        assert!(audio1.changed().await.is_ok() || audio1.has_changed().is_err());
        assert!(clip1.changed().await.is_ok() || clip1.has_changed().is_err());
    }
}
