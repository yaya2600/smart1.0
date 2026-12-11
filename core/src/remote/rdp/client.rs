//! `RdpConnection`：RDP 会话的建连、收帧、输入、缩放与断开。
//!
//! 建连、收帧、输入、缩放、断开均已接 ironrdp `ActiveStage`：握手在
//! [`connect`] 里一次跑完，之后把 socket 交给 [`super::session::run`] 独占，
//! 对外只留通道和原子量。对外语义保持不变：
//! - [`RdpConnection::connect`]：完整跑完协商，失败带稳定错误码返回；
//! - [`RdpConnection::next_frame`]：按 `timeout` 等待，返回 `None` 表示这段时间没有新帧；
//! - [`RdpConnection::send_input`]：编码后投递给会话任务，由单写者顺序写出；
//! - [`RdpConnection::resize`]、[`RdpConnection::close`]、[`RdpConnection::is_alive`]。
//!
//! 单用户本机工具：不校验证书链、不做 known_hosts，目标由调用方直接给。
//! 证书校验走 `ironrdp_tls::upgrade` 的默认策略（接受任意证书），与本机自签 RDP 服务一致。
//!
//! 为什么全部方法都用 `&self`：会话任务才是 socket 的唯一读写方，命令层只是
//! 投递意图；用内部可变性把「共享句柄」和「串行访问」分开，注册表里的
//! `Arc<RdpConnection>` 才能在帧泵与命令层之间直接 clone。std 锁内一律不 await。

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use ironrdp_pdu::rdp::capability_sets::InputFlags;
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndDvcState};

use super::RdpConnectOptions;
use super::audio::{AudioBackend, AudioSvcChannel};
use super::clipboard::{ClipboardBackend, RdpClipboardPayload};
use super::error::{RDP_CLOSED, RDP_CONNECT_FAILED, RDP_INPUT_FAILED, RdpError};
use super::frame::{FrameUpdate, clamp_desktop_size};
use super::pointer::RdpPointer;
use super::session::{self, FRAME_CHANNEL_CAPACITY, SessionCommand, SessionRuntime};
use crate::remote::REMOTE_LOG_TARGET;
use crate::remote::input::{RdpInputEncoder, RdpInputEvent};

/// 命令通道容量（条）。
///
/// 输入事件是高频小包，一次拖动可能连发几十条；64 条足够吸收一个渲染帧内的
/// 突发，再大只是把「输入延迟」换成「内存占用」。
const SESSION_COMMAND_CAPACITY: usize = 64;

/// 指针状态通道容量（条）。
///
/// 远端只会关心「最新光标状态」，旧状态没有重放价值；8 条足以吸收拖拽时
/// 位置更新与形状切换的突发，满了直接丢弃旧值由 `try_send` 保证不阻塞读循环。
const POINTER_CHANNEL_CAPACITY: usize = 8;

/// 剪贴板回流通道容量（条）。
///
/// 剪贴板是低频事件，一次复制只产生一条；8 条足够吸收「连续复制几次」的突发。
/// 满了丢新值：旧文本对用户已经没意义，且绝不能阻塞会话线程。
const CLIPBOARD_CHANNEL_CAPACITY: usize = 8;

/// 声音回流通道容量（块）。
///
/// 远端按约 10~30 ms 一块推 PCM，容量 32 约等于半秒到一秒的余量：前端偶发卡顿
/// 时还能续上，再多只会把「延迟」堆成「回声」。满了丢当前块，绝不阻塞读循环。
const AUDIO_CHANNEL_CAPACITY: usize = 32;

/// 主动关闭时等待会话线程优雅退出的上限。
///
/// 线程要先写出关闭 PDU 再退出；500 ms 足够一次本地环回往返。
/// 超时只记日志不阻塞销毁：线程不能 abort，会在下一次读事件或关闭命令处理后自行结束。
const CLOSE_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

/// 命令通道投递超时。
///
/// 会话线程卡在一次长写（网络拥塞）时命令通道会积压；AI 工具调用不能因此无限挂起，
/// 3 秒还没入队就按输入失败返回，让调用方重试或放弃，而不是把整轮对话吊死。
const RDP_CMD_SEND_TIMEOUT: Duration = Duration::from_secs(3);

/// 会话线程名。
///
/// 进程里可能同时开几条 RDP 会话；线程名固定，抓 dump / 看线程栈时能一眼认出，
/// 具体是哪条会话靠日志里的 host 区分。
const SESSION_THREAD_NAME: &str = "smartlink-rdp-session";

/// 一条 RDP 连接。
///
/// 句柄本身无状态机的可变引用要求：socket 归会话任务所有，这里只保留
/// 命令发送端、帧接收端与几个原子量，因此可以放进 `Arc` 共享。
pub struct RdpConnection {
    /// 所属会话 id（`RemoteSessionId::get()`），只用于日志关联。
    ///
    /// 进程里可能同时开多条 RDP 会话，日志只带 host 无法区分「同一个 IP 的旧连接
    /// 与新连接」；把会话 id 打进输入/缩放/断开日志，才能对上注册表与前端标签。
    session_id: u64,
    /// 目标主机名 / IP，只用于日志。
    host: String,
    /// 目标端口，只用于日志。
    port: u16,
    /// 键鼠编码器；按键状态与鼠标位置都保存在这里。
    ///
    /// 用 std 锁：编码是纯 CPU 操作，锁内不 await，短临界区比异步锁更省。
    encoder: Mutex<RdpInputEncoder>,
    /// 当前远端桌面宽度（已夹取、偶数对齐），供输入坐标换算读取。
    ///
    /// 与会话任务共享：重建激活（Deactivation-Reactivation）后服务端可能换尺寸，
    /// 由 `session::reactivate_stage` 直接写入，输入坐标换算立刻跟上。
    width: Arc<AtomicU16>,
    /// 当前远端桌面高度（已夹取、偶数对齐），供输入坐标换算读取。
    height: Arc<AtomicU16>,
    /// 与会话任务共享的帧序号；`0` 表示还没出过帧。
    sequence: Arc<AtomicU64>,
    /// 与会话任务共享的存活标记；对端关闭、协议终止或主动 `close` 都会置 `false`。
    alive: Arc<AtomicBool>,
    /// 关闭取消信号发送端：置 `true` 后立刻打断会话主循环与 `reactivate_stage` 的等待。
    close_tx: watch::Sender<bool>,
    /// 服务端是否通告了 FastPath 输入能力；没有就只能丢弃输入（慢速通道留 D-9）。
    input_fastpath: bool,
    /// 发给会话任务的命令队列。
    cmd_tx: mpsc::Sender<SessionCommand>,
    /// 会话任务产出的最新帧；容量很小，积压说明前端没在取帧。
    ///
    /// 用异步锁：`recv()` 要 `&mut Receiver`，而 `next_frame(&self)` 需要等待，
    /// 不能让两个调用方同时从同一个接收端取帧。
    frame_rx: AsyncMutex<mpsc::Receiver<FrameUpdate>>,
    /// 会话任务产出的远端光标状态；与帧通道同样用异步锁串行化消费。
    ///
    /// 指针是可选增强：命令层按需取一次，取不到就保持当前浏览器光标。
    pointer_rx: AsyncMutex<mpsc::Receiver<RdpPointer>>,
    /// 远端剪贴板载荷（文本或已暂存落盘的文件路径列表）。
    ///
    /// 与帧通道同样用异步锁串行化消费：`recv()` 需要 `&mut Receiver`。
    clipboard_rx: AsyncMutex<mpsc::Receiver<RdpClipboardPayload>>,
    /// 远端声音 PCM 块；RDPSND 动态通道收到 `wave` 后回流到这里。
    ///
    /// 同样是异步锁 + 单消费者；前端按块取走交给 `AudioContext` 排队回放。
    audio_rx: AsyncMutex<mpsc::Receiver<Vec<u8>>>,
    /// 会话线程句柄；`close` 时取走并等待退出，`request_close` / `Drop` 只 detach。
    ///
    /// 用 `std::thread::JoinHandle` 而不是 tokio 任务句柄：`session::run` 在
    /// `tokio::spawn` 下无法证明 `Send`（ironrdp 读取链的 HRTB 死角）；独立 OS 线程
    /// 里 `Handle::block_on` 不要求 future `Send`，socket 仍注册在主多线程运行时上，
    /// IO / 定时器照常被驱动（与 `connect_on_blocking_pool` 同一原理）。
    session: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl RdpConnection {
    /// 建连 + 协商，并把 socket 交给会话任务。
    ///
    /// `session_id` 由注册表传入，只为日志能关联到具体会话，不参与建连逻辑。
    pub async fn connect(session_id: u64, options: RdpConnectOptions) -> Result<Self, RdpError> {
        // rustls 的进程级 provider 只装一次，重复调用幂等；RDP TLS 握手前必须已装好。
        red_cell_common::tls::install_default_crypto_provider();

        let host = options.host.trim().to_owned();
        if host.is_empty() {
            return Err(RdpError::new(RDP_CONNECT_FAILED, "目标主机为空"));
        }
        let (width, height) = clamp_desktop_size(options.width, options.height);
        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            port = options.port,
            width,
            height,
            "RDP 开始建连"
        );

        // 剪贴板后端要在握手前建好：CLIPRDR 是静态通道，能力协商时就已注册。
        let (clipboard_tx, clipboard_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAPACITY);
        let clipboard_backend = Box::new(ClipboardBackend::new(session_id, clipboard_tx));
        // 声音两条通道并行挂：Windows 8+ 只有多传输 UDP 隧道才开 `AUDIO_PLAYBACK_DVC`，
        // 没有隧道时服务端退回静态 `RDPSND`。只挂 DVC 会协商成功却一块 wave 都收不到。
        // 两条通道都挂单调时钟，确保 WaveConfirm 回报准确的渲染延迟而非恒零。
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_CHANNEL_CAPACITY);
        let audio_origin = Instant::now();
        let static_audio = AudioSvcChannel::new(
            Rdpsnd::new(Box::new(AudioBackend::new(audio_tx.clone(), "static")))
                .with_clock(Box::new(move || audio_origin.elapsed())),
        );
        // DVC 走共享 state：`AUDIO_PLAYBACK_DVC` 协商格式，`AUDIO_PLAYBACK_LOSSY_DVC`
        // 复用同一份格式表接收码流；只挂前者会在 lossy 通道上静默丢音。
        let dvc_audio = RdpsndDvcState::new(Box::new(AudioBackend::new(audio_tx, "dvc")))
            .with_clock(Box::new(move || audio_origin.elapsed()));
        let (connection, framed) = session::handshake(
            &options,
            &host,
            width,
            height,
            clipboard_backend,
            static_audio,
            dvc_audio,
        )
        .await?;

        let input_flags = connection.input_flags;
        let input_fastpath = input_flags.contains(InputFlags::FASTPATH_INPUT)
            || input_flags.contains(InputFlags::FASTPATH_INPUT_2);
        if !input_fastpath {
            // 只在建连时提示一次：每个输入都提示会把日志刷满，而且这是服务端能力问题。
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                "RDP 服务端未通告 FastPath 输入能力，键鼠输入将不可用（慢速通道留 D-9）"
            );
        }

        // 会话中途不重建图像缓冲，所以宽高以协商值为准，而不是调用方的期望值。
        let desktop = connection.desktop_size;
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(desktop.width, desktop.height);

        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            port = options.port,
            share_id = connection.share_id,
            io_channel_id = connection.io_channel_id,
            width = desktop.width,
            height = desktop.height,
            input_fastpath,
            "RDP 协商完成，会话任务启动"
        );

        let (cmd_tx, cmd_rx) = mpsc::channel(SESSION_COMMAND_CAPACITY);
        let (frame_tx, frame_rx) = mpsc::channel(FRAME_CHANNEL_CAPACITY);
        let sequence = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let (close_tx, close_rx) = watch::channel(false);
        // 宽高与指针状态都要和会话任务共享：重建激活后会话会改写尺寸、推送新光标。
        let width = Arc::new(AtomicU16::new(desktop.width));
        let height = Arc::new(AtomicU16::new(desktop.height));
        let (pointer_tx, pointer_rx) = mpsc::channel(POINTER_CHANNEL_CAPACITY);

        // ironrdp 的读取链在 `Send` 证明上有 HRTB 死角，换成独立 OS 线程跑会话：
        // 新线程的 thread-local 是全新 NotEntered，`Handle::block_on` 不会 panic，
        // 且不要求 future `Send`；socket 仍注册在主多线程运行时上，IO / 定时器照常被驱动。
        let session_runtime = tokio::runtime::Handle::current();
        let session_sequence = Arc::clone(&sequence);
        let session_alive = Arc::clone(&alive);
        let session_width = Arc::clone(&width);
        let session_height = Arc::clone(&height);
        let session_pointer_tx = pointer_tx;
        let session_host = host.clone();
        let handle = std::thread::Builder::new()
            .name(SESSION_THREAD_NAME.to_owned())
            .spawn(move || {
                session_runtime.block_on(session::run(SessionRuntime {
                    connection,
                    framed,
                    input_fastpath,
                    sequence: session_sequence,
                    alive: session_alive,
                    close_rx,
                    width: session_width,
                    height: session_height,
                    pointer_tx: session_pointer_tx,
                    cmd_rx,
                    frame_tx,
                    host: session_host,
                }));
            })
            .map_err(|error| {
                // 线程建不起来时 socket 已随 `framed` / `connection` 一起丢弃，连接自然断开。
                RdpError::new(RDP_CONNECT_FAILED, format!("创建 RDP 会话线程失败: {error}"))
            })?;

        Ok(Self {
            session_id,
            host,
            port: options.port,
            encoder: Mutex::new(encoder),
            width,
            height,
            sequence,
            alive,
            close_tx,
            input_fastpath,
            cmd_tx,
            frame_rx: AsyncMutex::new(frame_rx),
            pointer_rx: AsyncMutex::new(pointer_rx),
            clipboard_rx: AsyncMutex::new(clipboard_rx),
            audio_rx: AsyncMutex::new(audio_rx),
            session: Mutex::new(Some(handle)),
        })
    }

    /// 等一帧新画面；返回 `None` 表示这段时间没有新帧（不是错误）。
    ///
    /// 通道容量为 [`FRAME_CHANNEL_CAPACITY`]（4），会话任务满了丢的是新帧并触发
    /// 下一帧整屏补齐，写端因此永不被阻塞。
    pub async fn next_frame(&self, timeout: Duration) -> Result<Option<FrameUpdate>, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let mut receiver = self.frame_rx.lock().await;
        match tokio::time::timeout(timeout, receiver.recv()).await {
            Ok(Some(frame)) => Ok(Some(frame)),
            Ok(None) => {
                // 发送端消失 = 会话任务已退出；这里必须同时把存活标记落下来，
                // 否则轮询方会一直往一个已经没人读的通道上等。
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
            Err(_) => Ok(None),
        }
    }

    /// 取一次远端光标状态；返回 `None` 表示这段时间没有新指针事件。
    ///
    /// 与 `next_frame` 同一套存活判定：发送端消失说明会话任务已退出，
    /// 这里同时把存活标记落下来，避免上层继续轮询一条死连接。
    pub async fn next_pointer(&self, timeout: Duration) -> Result<Option<RdpPointer>, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let mut receiver = self.pointer_rx.lock().await;
        match tokio::time::timeout(timeout, receiver.recv()).await {
            Ok(Some(pointer)) => Ok(Some(pointer)),
            Ok(None) => {
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
            Err(_) => Ok(None),
        }
    }

    /// 等待下一条远端光标状态（无超时空睡，供帧泵在 `select!` 中与 `next_frame` 并行等待）。
    pub async fn wait_pointer(&self) -> Result<RdpPointer, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let mut receiver = self.pointer_rx.lock().await;
        match receiver.recv().await {
            Some(pointer) => Ok(pointer),
            None => {
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
        }
    }

    /// 非阻塞排空一条已入队的远端光标状态；队列为空立刻返回 `Ok(None)`，不产生任何定时器睡眠。
    pub fn try_next_pointer(&self) -> Result<Option<RdpPointer>, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let Ok(mut receiver) = self.pointer_rx.try_lock() else {
            return Ok(None);
        };
        match receiver.try_recv() {
            Ok(pointer) => Ok(Some(pointer)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
        }
    }

    /// 取一次远端剪贴板载荷（文本或文件列表）；返回 `None` 表示这段时间远端没复制新内容。
    ///
    /// 与 `next_pointer` 同一套存活判定：发送端消失说明会话任务已退出。
    pub async fn next_clipboard(
        &self,
        timeout: Duration,
    ) -> Result<Option<RdpClipboardPayload>, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let mut receiver = self.clipboard_rx.lock().await;
        match tokio::time::timeout(timeout, receiver.recv()).await {
            Ok(Some(payload)) => Ok(Some(payload)),
            Ok(None) => {
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
            Err(_) => Ok(None),
        }
    }

    /// 取一块远端播放声音（8 字节格式头 + 协商出的 PCM16 数据，支持 8–192 kHz / 1–8 声道）；
    /// 返回 `None` 表示这段时间没有新数据。
    ///
    /// 与 `next_clipboard` 同一套存活判定：发送端消失说明会话任务已退出。
    /// 这里只管取块，解码与排队回放都在前端 `AudioContext`，本层不碰声卡。
    pub async fn next_audio(&self, timeout: Duration) -> Result<Option<Vec<u8>>, RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let mut receiver = self.audio_rx.lock().await;
        match tokio::time::timeout(timeout, receiver.recv()).await {
            Ok(Some(block)) => Ok(Some(block)),
            Ok(None) => {
                self.alive.store(false, Ordering::SeqCst);
                Err(RdpError::new(RDP_CLOSED, "连接已关闭"))
            }
            Err(_) => Ok(None),
        }
    }

    /// 把本地剪贴板文本交给远端（复制方向）。
    ///
    /// 只投递意图：真正的 `FormatList` 由会话任务在安全点发出，避免与读循环抢 socket。
    /// 文本超长时截断到协议上限 `CLIPRDR` 能承载的范围由后端自己判断，这里不校验。
    pub async fn set_clipboard(&self, text: String) -> Result<(), RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        info!(
            target: REMOTE_LOG_TARGET,
            session_id = self.session_id,
            host = %self.host,
            chars = text.chars().count(),
            "RDP 本地剪贴板已提交"
        );
        let command = SessionCommand::ClipboardText(text);
        tokio::time::timeout(RDP_CMD_SEND_TIMEOUT, self.cmd_tx.send(command))
            .await
            .map_err(|_| RdpError::new(RDP_INPUT_FAILED, "RDP 剪贴板命令通道拥塞（3 秒未入队）"))?
            .map_err(|_| RdpError::new(RDP_CLOSED, "会话任务已退出"))?;
        Ok(())
    }

    /// 把本地剪贴板文件路径列表交给远端（文件复制方向）。
    pub async fn set_clipboard_files(&self, paths: Vec<String>) -> Result<(), RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        if paths.is_empty() {
            return Ok(());
        }
        info!(
            target: REMOTE_LOG_TARGET,
            session_id = self.session_id,
            host = %self.host,
            count = paths.len(),
            "RDP 本地文件剪贴板已提交"
        );
        let command = SessionCommand::ClipboardFiles(paths);
        tokio::time::timeout(RDP_CMD_SEND_TIMEOUT, self.cmd_tx.send(command))
            .await
            .map_err(|_| RdpError::new(RDP_INPUT_FAILED, "RDP 剪贴板命令通道拥塞（3 秒未入队）"))?
            .map_err(|_| RdpError::new(RDP_CLOSED, "会话任务已退出"))?;
        Ok(())
    }

    /// 提交键鼠事件；编码在本方法内完成，写出由会话任务串行执行。
    pub async fn send_input(&self, events: &[RdpInputEvent]) -> Result<(), RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        if !self.input_fastpath {
            // 用户点不动鼠标时，这一条必须是 WARN 级别、默认 INFO 就能看见；
            // 建连时也打过一次同样的告警，这里按批再确认一次丢弃。
            warn!(
                target: REMOTE_LOG_TARGET,
                session_id = self.session_id,
                host = %self.host,
                count = events.len(),
                "服务端未通告 FastPath 输入能力，输入已丢弃"
            );
            return Ok(());
        }

        let width = self.width.load(Ordering::SeqCst);
        let height = self.height.load(Ordering::SeqCst);
        let encoded = {
            let mut encoder = self.encoder.lock().unwrap_or_else(|poison| poison.into_inner());
            encoder.set_viewport(width, height);
            encoder
                .encode_events(events)
                .map_err(|message| RdpError::new(RDP_INPUT_FAILED, message))?
        };
        if encoded.is_empty() {
            // 坐标没变、重复按下同一键，ironrdp 状态机会去重，这是正常结果；
            // 但排查「点了没反应」时必须知道被丢掉的是不是按键事件：
            // 纯移动降为 debug；含鼠标键则升为 warn，并把按下状态和坐标一起打出来。
            let click = events.iter().find_map(|event| match event {
                RdpInputEvent::MouseButton { pressed, x, y, .. } => Some((*pressed, *x, *y)),
                _ => None,
            });
            match click {
                Some((pressed, x, y)) => warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = self.session_id,
                    host = %self.host,
                    events = events.len(),
                    has_click = true,
                    pressed,
                    x,
                    y,
                    has_move = events
                        .iter()
                        .any(|event| matches!(event, RdpInputEvent::MouseMove { .. })),
                    "RDP 输入编码后为空（含鼠标键）：按键状态未变化，检查前端是否漏发抬起"
                ),
                None => debug!(
                    target: REMOTE_LOG_TARGET,
                    session_id = self.session_id,
                    host = %self.host,
                    events = events.len(),
                    "RDP 输入编码后为空（去重后无变化）"
                ),
            }
            return Ok(());
        }

        let count = encoded.len();
        let summary = summarize_input_events(events);
        let command = SessionCommand::Input(encoded);
        tokio::time::timeout(RDP_CMD_SEND_TIMEOUT, self.cmd_tx.send(command))
            .await
            .map_err(|_| RdpError::new(RDP_INPUT_FAILED, "RDP 输入通道拥塞（3 秒未入队）"))?
            .map_err(|_| RdpError::new(RDP_CLOSED, "会话任务已退出"))?;
        // 严禁把 Text 原文或按键键码写进日志（防明文密码落盘）；纯鼠标移动降到 debug 避免刷屏。
        if summary.is_move_only() {
            debug!(
                target: REMOTE_LOG_TARGET,
                session_id = self.session_id,
                host = %self.host,
                moves = summary.moves,
                encoded = count,
                "RDP 鼠标移动已提交"
            );
        } else {
            info!(
                target: REMOTE_LOG_TARGET,
                session_id = self.session_id,
                host = %self.host,
                events = events.len(),
                encoded = count,
                moves = summary.moves,
                buttons = summary.buttons,
                wheels = summary.wheels,
                keys = summary.keys,
                text_chars = summary.text_chars,
                "RDP 输入已提交"
            );
        }
        Ok(())
    }

    /// 请求远端桌面改成指定尺寸。
    ///
    /// 不提前改写本地视口宽高：若远端不支持 DisplayControl 或尚未确认新尺寸，
    /// 提前收窄 `self.width`/`self.height` 会导致鼠标坐标被钳死而点不到右/下区域。
    /// 真正的宽高仅在服务端完成重建激活（`session::handshake::reactivate_stage`）后回写。
    pub async fn resize(&self, width: u16, height: u16) -> Result<(), RdpError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(RdpError::new(RDP_CLOSED, "连接已关闭"));
        }
        let (width, height) = clamp_desktop_size(width, height);
        info!(
            target: REMOTE_LOG_TARGET,
            session_id = self.session_id,
            host = %self.host,
            width,
            height,
            "RDP 已提交远端桌面缩放请求"
        );
        let command = SessionCommand::Resize { width, height };
        tokio::time::timeout(RDP_CMD_SEND_TIMEOUT, self.cmd_tx.send(command))
            .await
            .map_err(|_| RdpError::new(RDP_INPUT_FAILED, "RDP 缩放命令通道拥塞（3 秒未入队）"))?
            .map_err(|_| RdpError::new(RDP_CLOSED, "会话任务已退出"))?;
        Ok(())
    }

    /// 主动断开：通知会话任务写关闭 PDU，等它退出后返回。
    ///
    /// 消费 `self`：关闭之后句柄不该再被使用，交给类型系统保证。
    pub async fn close(self) -> Result<(), RdpError> {
        self.alive.store(false, Ordering::SeqCst);
        self.close_tx.send_replace(true);
        // 用 try_send：关闭命令不能等通道腾位置，否则会话线程卡死时这里会把
        // 关闭路径一起挂住。投不进去就靠 `close_tx` 与下面的 join 兜底。
        if self.cmd_tx.try_send(SessionCommand::Close).is_err() {
            debug!(
                target: REMOTE_LOG_TARGET,
                host = %self.host,
                "RDP 关闭命令未投递（通道已满或会话已退出）"
            );
        }
        self.stop_session(CLOSE_JOIN_TIMEOUT).await;
        info!(target: REMOTE_LOG_TARGET, host = %self.host, port = self.port, "RDP 连接已关闭");
        Ok(())
    }

    /// 连接是否仍可用。
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// 最近一次产出的帧序号；`0` 表示还没出过帧。
    pub fn last_sequence(&self) -> u64 {
        self.sequence.load(Ordering::SeqCst)
    }

    /// 不等待地请求关闭：投递关闭命令与取消信号后 detach 会话线程。
    ///
    /// 给注册表的 `close` 用：`Arc` 还有别的持有者时没法调消费型的
    /// [`RdpConnection::close`]，但也不能把会话线程留在后台继续读 socket。
    /// 线程不能 abort，这里置死标记 + 取消信号 + detach，由线程立刻中止等待并退出。
    pub(crate) fn request_close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        self.close_tx.send_replace(true);
        let _ = self.cmd_tx.try_send(SessionCommand::Close);
        // 取走句柄后直接丢弃即 detach；不能在这里 join，会占住调用方的异步工作线程。
        drop(self.session.lock().unwrap_or_else(|poison| poison.into_inner()).take());
    }

    /// 取走会话线程句柄，给它 `grace` 时间自然退出。
    ///
    /// 线程不能 abort，只能等 `session::run` 自己看到存活标记为 false 后退出；
    /// `join` 是阻塞调用，必须放进阻塞线程池，不能占住异步工作线程。
    /// 句柄在锁内 `take` 后立刻放锁，等待阶段不持有任何锁。
    async fn stop_session(&self, grace: Duration) {
        let handle = self.session.lock().unwrap_or_else(|poison| poison.into_inner()).take();
        let Some(handle) = handle else {
            return;
        };
        let joined = tokio::task::spawn_blocking(move || {
            // 线程内部的 panic 已由它自己的栈回溯体现，这里不再重复上报。
            let _ = handle.join();
        });
        if tokio::time::timeout(grace, joined).await.is_err() {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %self.host,
                "RDP 会话线程未在期限内退出，已放弃等待（线程会在下一次读事件后自行结束）"
            );
        }
    }
}

impl Drop for RdpConnection {
    /// 句柄被丢弃时兜底请求关闭：注册表 `retire_slot` 已先停掉帧泵，
    /// 但如果调用方直接丢掉 `RdpConnection`，这里必须让会话线程自己退出。
    ///
    /// 线程不可 abort，只能置死 + 取消信号 + detach；`Drop` 里不能阻塞，否则会卡住异步运行时。
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        self.close_tx.send_replace(true);
        let _ = self.cmd_tx.try_send(SessionCommand::Close);
        drop(self.session.lock().unwrap_or_else(|poison| poison.into_inner()).take());
    }
}

#[cfg(test)]
impl RdpConnection {
    /// 测试用占位连接：不碰网络，让离线用例能验证状态与编码路径。
    fn placeholder(alive: bool) -> Self {
        let (width, height) = clamp_desktop_size(1920, 1080);
        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(width, height);

        // 接收端立即丢弃：`send_input` 会走投递失败分支，正好覆盖「会话已退出」。
        let (cmd_tx, cmd_rx) = mpsc::channel(SESSION_COMMAND_CAPACITY);
        drop(cmd_rx);
        // 发送端立即丢弃：`next_frame` 的 `recv()` 返回 `None`，覆盖断连判定。
        let (frame_tx, frame_rx) = mpsc::channel(FRAME_CHANNEL_CAPACITY);
        drop(frame_tx);
        // 指针发送端同样立即丢弃：覆盖「会话已退出」时 `next_pointer` 的判定。
        let (pointer_tx, pointer_rx) = mpsc::channel(POINTER_CHANNEL_CAPACITY);
        drop(pointer_tx);
        // 剪贴板发送端同样立即丢弃：覆盖「会话已退出」时 `next_clipboard` 的判定。
        let (clipboard_tx, clipboard_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAPACITY);
        drop(clipboard_tx);
        // 声音发送端同样立即丢弃：覆盖「会话已退出」时 `next_audio` 的判定。
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_CHANNEL_CAPACITY);
        drop(audio_tx);
        let (close_tx, _close_rx) = watch::channel(false);

        Self {
            session_id: 0,
            host: "127.0.0.1".to_owned(),
            port: 3389,
            encoder: Mutex::new(encoder),
            width: Arc::new(AtomicU16::new(width)),
            height: Arc::new(AtomicU16::new(height)),
            sequence: Arc::new(AtomicU64::new(0)),
            alive: Arc::new(AtomicBool::new(alive)),
            close_tx,
            input_fastpath: true,
            cmd_tx,
            frame_rx: AsyncMutex::new(frame_rx),
            pointer_rx: AsyncMutex::new(pointer_rx),
            clipboard_rx: AsyncMutex::new(clipboard_rx),
            audio_rx: AsyncMutex::new(audio_rx),
            session: Mutex::new(None),
        }
    }
}

/// 一批前端输入事件的脱敏计数摘要，仅用于日志统计，绝不记录按键键码或文本原文。
#[derive(Debug, Default, PartialEq, Eq)]
struct InputSummary {
    /// 鼠标移动事件条数。
    moves: usize,
    /// 鼠标按键事件条数。
    buttons: usize,
    /// 滚轮事件条数。
    wheels: usize,
    /// 键盘按键事件条数。
    keys: usize,
    /// 文本注入的 Unicode 字符总数（仅统计长度，不含内容）。
    text_chars: usize,
}

impl InputSummary {
    /// 本批是否全部由纯鼠标移动构成（用于降级到 `debug!` 避免刷屏）。
    fn is_move_only(&self) -> bool {
        self.moves > 0
            && self.buttons == 0
            && self.wheels == 0
            && self.keys == 0
            && self.text_chars == 0
    }
}

/// 统计输入批次的各类事件数量，不拷贝也不格式化任何明文内容。
fn summarize_input_events(events: &[RdpInputEvent]) -> InputSummary {
    let mut summary = InputSummary::default();
    for event in events {
        match event {
            RdpInputEvent::MouseMove { .. } => summary.moves += 1,
            RdpInputEvent::MouseButton { .. } => summary.buttons += 1,
            RdpInputEvent::Wheel { .. } => summary.wheels += 1,
            RdpInputEvent::Key { .. } => summary.keys += 1,
            RdpInputEvent::Text { text } => summary.text_chars += text.chars().count(),
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_alive_starts_false_without_connection() {
        let connection = RdpConnection::placeholder(false);
        assert!(!connection.is_alive());
        assert_eq!(connection.last_sequence(), 0);
    }

    #[test]
    fn input_encoder_maps_known_key_and_rejects_unknown() {
        let connection = RdpConnection::placeholder(true);
        // 锁内编码：与 `send_input` 走同一条路径，验证编码器本身而不是绕开它。
        let mut encoder = connection.encoder.lock().unwrap_or_else(|poison| poison.into_inner());
        let pressed = [RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: true }];
        let encoded = encoder.encode_events(&pressed).expect("KeyA 属于白名单，应编码成功");
        assert!(!encoded.is_empty());

        let unknown = [RdpInputEvent::Key { code: "KeyÅ".to_owned(), pressed: true }];
        assert!(encoder.encode_events(&unknown).is_err());
    }

    #[tokio::test]
    async fn next_frame_without_stream_reports_closed() {
        let connection = RdpConnection::placeholder(true);
        let error = connection
            .next_frame(Duration::from_millis(1))
            .await
            .expect_err("帧通道发送端已消失应报 RDP_CLOSED");
        assert_eq!(error.code(), RDP_CLOSED);
        assert!(!connection.is_alive());
    }

    #[tokio::test]
    async fn next_pointer_without_stream_reports_closed() {
        let connection = RdpConnection::placeholder(true);
        let error = connection
            .next_pointer(Duration::from_millis(1))
            .await
            .expect_err("指针通道发送端已消失应报 RDP_CLOSED");
        assert_eq!(error.code(), RDP_CLOSED);
        assert!(!connection.is_alive());
    }

    #[tokio::test]
    async fn next_clipboard_without_stream_reports_closed() {
        let connection = RdpConnection::placeholder(true);
        let error = connection
            .next_clipboard(Duration::from_millis(1))
            .await
            .expect_err("剪贴板通道发送端已消失应报 RDP_CLOSED");
        assert_eq!(error.code(), RDP_CLOSED);
        assert!(!connection.is_alive());
    }

    #[tokio::test]
    async fn next_audio_without_stream_reports_closed() {
        let connection = RdpConnection::placeholder(true);
        let error = connection
            .next_audio(Duration::from_millis(1))
            .await
            .expect_err("声音通道发送端已消失应报 RDP_CLOSED");
        assert_eq!(error.code(), RDP_CLOSED);
        assert!(!connection.is_alive());
    }

    #[tokio::test]
    async fn set_clipboard_after_close_is_rejected() {
        let connection = RdpConnection::placeholder(false);
        let error = connection
            .set_clipboard("hello".to_owned())
            .await
            .expect_err("已关闭的连接不应接受剪贴板写入");
        assert_eq!(error.code(), RDP_CLOSED);
    }

    #[tokio::test]
    async fn send_input_after_close_is_rejected() {
        let connection = RdpConnection::placeholder(false);
        let error = connection
            .send_input(&[RdpInputEvent::MouseMove { x: 1, y: 2 }])
            .await
            .expect_err("已关闭的连接不应接受输入");
        assert_eq!(error.code(), RDP_CLOSED);
    }

    #[test]
    fn summarize_input_events_counts_without_leaking_text() {
        let move_only = summarize_input_events(&[
            RdpInputEvent::MouseMove { x: 10, y: 20 },
            RdpInputEvent::MouseMove { x: 30, y: 40 },
        ]);
        assert!(move_only.is_move_only());
        assert_eq!(move_only.moves, 2);

        let mixed = summarize_input_events(&[
            RdpInputEvent::Key { code: "KeyA".to_owned(), pressed: true },
            RdpInputEvent::Text { text: "s3cr3t!".to_owned() },
        ]);
        assert!(!mixed.is_move_only());
        assert_eq!(mixed.keys, 1);
        assert_eq!(mixed.text_chars, 7);
        let debug_repr = format!("{mixed:?}");
        assert!(!debug_repr.contains("s3cr3t!"), "输入摘要绝不能包含明文文本");
    }

    #[tokio::test]
    async fn resize_does_not_mutate_local_viewport_before_server_reactivation() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(SESSION_COMMAND_CAPACITY);
        let (frame_tx, frame_rx) = mpsc::channel(FRAME_CHANNEL_CAPACITY);
        drop(frame_tx);
        let (pointer_tx, pointer_rx) = mpsc::channel(POINTER_CHANNEL_CAPACITY);
        drop(pointer_tx);
        let (clipboard_tx, clipboard_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAPACITY);
        drop(clipboard_tx);
        let (audio_tx, audio_rx) = mpsc::channel(AUDIO_CHANNEL_CAPACITY);
        drop(audio_tx);
        let (close_tx, _close_rx) = watch::channel(false);

        let mut encoder = RdpInputEncoder::new();
        encoder.set_viewport(1920, 1080);
        let connection = RdpConnection {
            session_id: 1,
            host: "127.0.0.1".to_owned(),
            port: 3389,
            encoder: Mutex::new(encoder),
            width: Arc::new(AtomicU16::new(1920)),
            height: Arc::new(AtomicU16::new(1080)),
            sequence: Arc::new(AtomicU64::new(0)),
            alive: Arc::new(AtomicBool::new(true)),
            close_tx,
            input_fastpath: true,
            cmd_tx,
            frame_rx: AsyncMutex::new(frame_rx),
            pointer_rx: AsyncMutex::new(pointer_rx),
            clipboard_rx: AsyncMutex::new(clipboard_rx),
            audio_rx: AsyncMutex::new(audio_rx),
            session: Mutex::new(None),
        };

        connection.resize(800, 600).await.expect("缩放请求应入队成功");
        assert_eq!(connection.width.load(Ordering::SeqCst), 1920, "服务端重建激活前不得提前收窄宽");
        assert_eq!(
            connection.height.load(Ordering::SeqCst),
            1080,
            "服务端重建激活前不得提前收窄高"
        );
        match cmd_rx.try_recv().expect("命令队列应收到 Resize") {
            SessionCommand::Resize { width, height } => assert_eq!((width, height), (800, 600)),
            _ => panic!("预期收到 SessionCommand::Resize"),
        }
    }
}
