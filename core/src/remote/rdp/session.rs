//! RDP 会话任务：建连握手 + `ActiveStage` 驱动。
//!
//! 按职责拆为三个子模块，对外只暴露 [`handshake`]、[`run`] 与会话通信类型：
//! - [`handshake`]：TCP / X.224 / TLS / CredSSP 握手、桌面尺寸边界校验与重建激活序列；
//! - [`channels`]：CLIPRDR 剪贴板意图刷写 / 超时驱动与 DisplayControl 缩放队列补发；
//! - [`loop_drive`]：独立写任务、主 `select!` 循环、脏矩形提取与 `ActiveStageOutput` 分派。
//!
//! 为什么写半部要独立：ironrdp 的 `FramedWrite::write_all` 明确不可取消，
//! 不能和 `read_pdu` 一起放进 `select!`；因此写半部独占一个任务，所有待发帧先排进
//! `outbox`，由写任务按 FIFO 写出，主循环只做非阻塞投递。

mod channels;
mod handshake;
mod loop_drive;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf};
use tokio::sync::{mpsc, watch};

use ironrdp_pdu::input::fast_path::FastPathInputEvent;

use super::frame::FrameUpdate;
use super::pointer::RdpPointer;

pub(crate) use handshake::handshake;
pub(crate) use loop_drive::run;

/// 帧通道容量：只留最新几帧，满了丢新帧并触发下一帧整屏补齐（`force_full_frame`）。
///
/// 4 帧在延迟与短暂渲染抖动之间折中；一旦通道满丢弃增量脏矩形，会话循环会置位
/// `force_full_frame` 强制下一帧发整屏，避免后续增量叠加出错导致永久花屏。
pub(super) const FRAME_CHANNEL_CAPACITY: usize = 4;

/// 单次 socket 写入的上限。
///
/// 对端不读、发送缓冲满时 `write_all` 会永久 await；写任务加超时即可判会话失效，
/// 让前端重连，绝不拖着整个会话假死。
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// 排队等待重发的缩放请求。
///
/// 用户（或 AI）常在建连后立刻要求缩放，此时 DisplayControl 能力包可能还没到；
/// 请求不能丢，也不能无限重发，所以带上「下次可发时间」和「已发次数」两个状态。
pub(super) struct PendingResize {
    /// 目标桌面宽度（像素）。
    pub(super) width: u16,
    /// 目标桌面高度（像素）。
    pub(super) height: u16,
    /// 下一次允许重发的时间点；早于它只等待，不发包。
    pub(super) next_attempt: Instant,
    /// 已下发次数，用于上限判定与日志。
    pub(super) attempts: u32,
}

impl PendingResize {
    /// 新建一个立即允许首次下发的请求。
    pub(super) fn new(width: u16, height: u16) -> Self {
        Self { width, height, next_attempt: Instant::now(), attempts: 0 }
    }
}

/// TLS 升级后的流类型要跨 `TcpStream` 与 `TlsStream<TcpStream>` 两种具体类型，用 trait object 擦除。
pub(crate) trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> AsyncReadWrite for T {}

/// 协商完成后留在手上的帧流。
pub(crate) type SessionFramed = ironrdp_tokio::TokioFramed<Box<dyn AsyncReadWrite>>;

/// 拆帧后的读半部：保留 `read_pdu` 与 `last_read_at`。
pub(super) type SessionReader = ironrdp_tokio::TokioFramed<ReadHalf<Box<dyn AsyncReadWrite>>>;

/// 拆帧后的写半部：只剩 `write_all`，且明确不可取消。
pub(super) type SessionWriter = ironrdp_tokio::TokioFramed<WriteHalf<Box<dyn AsyncReadWrite>>>;

/// 从命令层发给会话任务的指令。
///
/// 用通道而不是共享锁：会话循环是唯一能碰 socket 的一方，命令层只投递意图，
/// 避免「读帧」和「写输入」抢同一把锁把帧序拖住。
pub(crate) enum SessionCommand {
    /// 一批已编码的 FastPath 键鼠事件。
    Input(Vec<FastPathInputEvent>),
    /// 请求远端桌面改成指定尺寸（像素，已夹取）。
    Resize {
        /// 目标桌面宽度（像素）。
        width: u16,
        /// 目标桌面高度（像素）。
        height: u16,
    },
    /// 本地剪贴板文本，交给 CLIPRDR 通告给远端。
    ClipboardText(String),
    /// 本地剪贴板文件路径列表（`CF_HDROP`），扫描后交给 CLIPRDR `initiate_file_copy` 通告给远端。
    ClipboardFiles(Vec<String>),
    /// 发关闭 PDU 后退出会话循环。
    Close,
}

/// 会话循环持有的全部状态。
///
/// 用结构体而不是一长串参数：`run` 内部按模块拆开时调用点保持清晰。
pub(crate) struct SessionRuntime {
    /// 协商结果：`ActiveStage` 的构造字段都从这里取。
    pub(crate) connection: ironrdp_connector::ConnectionResult,
    /// 已完成 TLS/CredSSP 的帧流。
    pub(crate) framed: SessionFramed,
    /// 服务端是否允许 FastPath 输入；不允许时输入只能丢弃（慢速通道留 D-9）。
    pub(crate) input_fastpath: bool,
    /// 与 `RdpConnection` 共享的帧序号，供 `last_sequence` 直读。
    pub(crate) sequence: Arc<AtomicU64>,
    /// 与 `RdpConnection` 共享的存活标记。
    pub(crate) alive: Arc<AtomicBool>,
    /// 关闭取消信号：外部 `close` / `request_close` / `Drop` 置 `true` 后，
    /// 主循环与 `reactivate_stage` 立刻中断等待，避免卡死 15 秒。
    pub(crate) close_rx: watch::Receiver<bool>,
    /// 命令接收端。
    pub(crate) cmd_rx: mpsc::Receiver<SessionCommand>,
    /// 帧发送端；满了就丢帧并触发下一帧整屏补齐，不阻塞协议处理。
    pub(crate) frame_tx: mpsc::Sender<FrameUpdate>,
    /// 与 `RdpConnection` 共享的远端桌面宽度：仅在服务端确认重建激活后更新。
    pub(crate) width: Arc<AtomicU16>,
    /// 与 `RdpConnection` 共享的远端桌面高度，理由同 `width`。
    pub(crate) height: Arc<AtomicU16>,
    /// 指针状态发送端；只保留最新态，满了就丢。
    pub(crate) pointer_tx: mpsc::Sender<RdpPointer>,
    /// 目标主机名，只用于日志。
    pub(crate) host: String,
}

/// 会话循环的下一步意图：继续等、停下，或先重建激活再继续。
pub(super) enum LoopControl {
    /// 继续等命令/协议数据。
    Continue,
    /// 会话已终止（对端关闭、协议要求断开、帧通道消失）。
    Stop,
    /// 服务端要求 Deactivation-Reactivation：回到循环顶部重跑激活序列。
    Reactivate,
}

/// 等待外部关闭取消信号变为 `true`（或发送端全部关闭）。
pub(super) async fn wait_for_close(close_rx: &mut watch::Receiver<bool>) {
    if *close_rx.borrow() {
        return;
    }
    while close_rx.changed().await.is_ok() {
        if *close_rx.borrow() {
            return;
        }
    }
}
