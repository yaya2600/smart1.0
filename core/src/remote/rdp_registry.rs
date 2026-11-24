//! RDP 连接表：进程内保存 `RdpConnection`，并由每个会话自己的帧泵把最新画面留在内存。
//!
//! 为什么单独成表：命令层是无状态的参数装配层，不持有长连接；RDP 需要
//! 「一条连接 + 一个持续收帧的任务 + 一份最新帧缓存」，这三样必须活到会话关闭。
//! 表只在单进程内存里存在，进程退出即消失，不做持久化（持久化的是目标簿与保险箱）。
//!
//! 前端每次轮询只拿「比上次新的帧」，靠 [`RdpSlot::last_delivered`] 去重；
//! 否则同一帧会被反复编成 JPEG 回传，白白吃掉 CPU 与 IPC 带宽。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use image::RgbImage;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::image_encode;
use crate::remote::REMOTE_LOG_TARGET;
use crate::remote::input::RdpInputEvent;
use crate::remote::rdp::error::{RDP_CLOSED, RDP_IO_ERROR, RdpError};
use crate::remote::rdp::frame::BYTES_PER_PIXEL;
use crate::remote::rdp::{RdpConnectOptions, RdpConnection, RdpFrame};

/// 单次等帧的超时：既决定空闲时的 CPU 占用，也决定首帧最多晚多久被取到。
///
/// 200 ms 是折中值：再短会让帧泵每秒空转几十次，再长会让拖窗口这类连续画面
/// 出现肉眼可感的卡顿。
pub const FRAME_WAIT_TIMEOUT: Duration = Duration::from_millis(200);

/// 连续多少次「没取到帧」就判定链路僵死并停泵。
///
/// 150 次按 [`FRAME_WAIT_TIMEOUT`] 折算约 30 秒：正常桌面即使静止，RDP 服务端
/// 也会周期性发来重绘/心跳；连续半分钟既没帧也没从错误里恢复，继续等下去只是
/// 让前端一直轮询一张旧图，不如标记失效让用户重连。
pub const FRAME_PUMP_MAX_ERRORS: u32 = 150;

/// RGB 三通道数：JPEG 编码器只吃 R、G、B，alpha 在这里被丢弃。
const RGB_CHANNEL_COUNT: usize = 3;
/// RGBA 缓冲里红通道的下标。
const RED_INDEX: usize = 0;
/// RGBA 缓冲里绿通道的下标。
const GREEN_INDEX: usize = 1;
/// RGBA 缓冲里蓝通道的下标。
const BLUE_INDEX: usize = 2;

/// 一条 RDP 会话在连接表里的全部状态。
///
/// `conn` 用 `Option` 是因为 [`RdpConnection::close`] 是消费型方法：关闭时必须
/// 先把连接取出来才能调用，之后再放回去也没有意义。
struct RdpSlot {
    /// 连接本体。异步锁保证「帧泵读帧」与「命令层发输入」不会并发操作同一个 socket。
    conn: AsyncMutex<Option<RdpConnection>>,
    /// 帧泵写入的最新一帧；命令层只读这里，不去碰连接。
    latest: Mutex<Option<RdpFrame>>,
    /// 最近一次被前端取走的帧序号；与 `latest.sequence` 相同表示没有新帧。
    last_delivered: AtomicU64,
    /// 连接是否仍可用；对端断开、连续取帧失败或主动关闭都会置 `false`。
    alive: AtomicBool,
    /// 帧泵任务句柄；关闭与替换会话时用它 abort，避免孤儿任务继续读 socket。
    pump: Mutex<Option<JoinHandle<()>>>,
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
        let connection = connect_on_blocking_pool(options).await?;
        let slot = Arc::new(RdpSlot {
            conn: AsyncMutex::new(Some(connection)),
            latest: Mutex::new(None),
            last_delivered: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            pump: Mutex::new(None),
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
        info!(target: REMOTE_LOG_TARGET, session_id = id, "RDP 会话已登记，帧泵启动");
        Ok(())
    }

    /// 取一帧「比上次更新」的画面；没有新帧返回 `None`。
    ///
    /// 去重在持锁期间完成：同一时刻多个轮询者只能有一个拿到该序号，
    /// 不会出现两个请求同时回同一帧的浪费。
    pub fn frame(&self, id: u64) -> Option<RdpFrame> {
        let slot = self.slot(id)?;
        let latest = slot.latest.lock().unwrap_or_else(|poison| poison.into_inner());
        let frame = latest.as_ref()?;
        if slot.last_delivered.load(Ordering::SeqCst) == frame.sequence {
            return None;
        }
        slot.last_delivered.store(frame.sequence, Ordering::SeqCst);
        Some(frame.clone())
    }

    /// 提交一批键鼠事件；会话不存在或已关闭返回 `RDP_CLOSED`。
    pub async fn input(&self, id: u64, events: Vec<RdpInputEvent>) -> Result<(), RdpError> {
        let slot =
            self.slot(id).ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话不存在或已关闭"))?;
        let mut guard = slot.conn.lock().await;
        let connection =
            guard.as_mut().ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话已关闭"))?;
        connection.send_input(&events).await
    }

    /// 请求远端桌面改成指定尺寸；尺寸夹取由 `RdpConnection` 内部统一处理。
    pub async fn resize(&self, id: u64, width: u16, height: u16) -> Result<(), RdpError> {
        let slot =
            self.slot(id).ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话不存在或已关闭"))?;
        let mut guard = slot.conn.lock().await;
        let connection =
            guard.as_mut().ok_or_else(|| RdpError::new(RDP_CLOSED, "RDP 会话已关闭"))?;
        connection.resize(width, height).await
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
        retire_slot(&slot);
        let connection = slot.conn.lock().await.take();
        match connection {
            Some(connection) => connection.close().await,
            None => Ok(()),
        }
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
async fn connect_on_blocking_pool(options: RdpConnectOptions) -> Result<RdpConnection, RdpError> {
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(RdpConnection::connect(options)))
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

/// 停掉一个槽位的帧泵并标记失效；不关闭连接（连接随 `RdpConnection` 的 Drop 释放）。
fn retire_slot(slot: &RdpSlot) {
    slot.alive.store(false, Ordering::SeqCst);
    let handle = slot.pump.lock().unwrap_or_else(|poison| poison.into_inner()).take();
    if let Some(handle) = handle {
        handle.abort();
    }
}

/// 帧泵主循环：反复等帧，有帧就写 `latest`，连续失败到阈值就停。
///
/// `Ok(None)` 只代表「这个超时窗口内没有新帧」，不写 `latest`，也不清空上一帧：
/// 桌面静止时前端应当继续显示最后一张图，而不是黑屏。
async fn run_frame_pump(id: u64, slot: Arc<RdpSlot>) {
    let mut consecutive = 0u32;
    loop {
        if !slot.alive.load(Ordering::SeqCst) {
            break;
        }
        let result = {
            let mut guard = slot.conn.lock().await;
            match guard.as_mut() {
                Some(connection) => connection.next_frame(FRAME_WAIT_TIMEOUT).await,
                // 连接已被 `close` 取走：泵没有继续存在的意义。
                None => break,
            }
        };
        match result {
            Ok(Some(frame)) => {
                consecutive = 0;
                let mut latest = slot.latest.lock().unwrap_or_else(|poison| poison.into_inner());
                *latest = Some(frame);
            }
            Ok(None) => {
                consecutive = consecutive.saturating_add(1);
            }
            Err(error) => {
                consecutive = consecutive.saturating_add(1);
                warn!(
                    target: REMOTE_LOG_TARGET,
                    session_id = id,
                    code = error.code(),
                    %error,
                    "RDP 取帧失败"
                );
            }
        }
        if consecutive >= FRAME_PUMP_MAX_ERRORS {
            slot.alive.store(false, Ordering::SeqCst);
            error!(
                target: REMOTE_LOG_TARGET,
                session_id = id,
                consecutive,
                "RDP 帧泵连续无帧/出错达到上限，停止该会话"
            );
            break;
        }
    }
    info!(target: REMOTE_LOG_TARGET, session_id = id, "RDP 帧泵已退出");
}

/// 把一帧 RGBA 快照编成 JPEG 字节。
///
/// 放在 core 而不是命令层：master 不依赖 `image` crate，而 RDP 取帧与读屏
/// 必须共用同一条 `image_encode` 路径，否则两处的缩放/质量参数会各改各的、
/// 最终同一块桌面在两个功能里画出来不一样。
///
/// 返回的 `String` 已带稳定错误码前缀（`INVALID_FRAME` / `IMAGE_ENCODE_FAILED`），
/// 命令层可以直接透传给前端。
pub fn encode_frame_jpeg(frame: &RdpFrame, quality: u8) -> Result<Vec<u8>, String> {
    let pixel_count = usize::from(frame.width) * usize::from(frame.height);
    let expected = pixel_count * BYTES_PER_PIXEL;
    if frame.rgba.len() != expected {
        return Err(format!(
            "INVALID_FRAME: RGBA 缓冲长度 {} 与 {}x{} 不符（应为 {}）",
            frame.rgba.len(),
            frame.width,
            frame.height,
            expected
        ));
    }

    let mut rgb = Vec::with_capacity(pixel_count * RGB_CHANNEL_COUNT);
    // 长度已经严格校验过，切出来的尾部一定为空，直接丢弃。
    let (pixels, _trailing) = frame.rgba.as_chunks::<BYTES_PER_PIXEL>();
    for pixel in pixels {
        rgb.push(pixel[RED_INDEX]);
        rgb.push(pixel[GREEN_INDEX]);
        rgb.push(pixel[BLUE_INDEX]);
    }
    let image = RgbImage::from_raw(u32::from(frame.width), u32::from(frame.height), rgb)
        .ok_or_else(|| "INVALID_FRAME: RGB 缓冲尺寸与桌面尺寸不匹配".to_owned())?;
    image_encode::encode_jpeg(&image, quality).map_err(|error| error.to_string())
}

#[cfg(test)]
impl RdpSlot {
    /// 造一个不连网的槽：只用于验证去重与生命周期，不参与真实传输。
    fn for_test() -> Self {
        Self {
            conn: AsyncMutex::new(None),
            latest: Mutex::new(None),
            last_delivered: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            pump: Mutex::new(None),
        }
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
    use crate::image_encode::DEFAULT_JPEG_QUALITY;

    #[test]
    fn encode_frame_jpeg_produces_jpeg_magic() {
        let frame = RdpFrame::new(2, 2, vec![200u8; 2 * 2 * BYTES_PER_PIXEL], 1)
            .expect("长度正确应组帧成功");
        let bytes = encode_frame_jpeg(&frame, DEFAULT_JPEG_QUALITY).expect("应编码成功");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG 必须以 FFD8 开头");
    }

    #[test]
    fn encode_frame_jpeg_rejects_short_buffer() {
        let frame = RdpFrame { width: 2, height: 2, rgba: vec![0u8; 3], sequence: 1 };
        let error = encode_frame_jpeg(&frame, DEFAULT_JPEG_QUALITY).expect_err("长度不符应报错");
        assert!(error.starts_with("INVALID_FRAME:"), "错误应带稳定码前缀：{error}");
    }

    #[test]
    fn frame_returns_each_sequence_once() {
        let registry = RdpRegistry::new();
        let slot = Arc::new(RdpSlot::for_test());
        let first = RdpFrame::new(1, 1, vec![0u8; BYTES_PER_PIXEL], 1).expect("长度正确");
        *slot.latest.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(first);
        registry.insert_for_test(7, Arc::clone(&slot));

        assert_eq!(registry.frame(7).expect("首帧应返回").sequence, 1);
        assert!(registry.frame(7).is_none(), "同一序号第二次取应为无新帧");

        let second = RdpFrame::new(1, 1, vec![9u8; BYTES_PER_PIXEL], 2).expect("长度正确");
        *slot.latest.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(second);
        assert_eq!(registry.frame(7).expect("新序号应返回").sequence, 2);
    }

    #[tokio::test]
    async fn close_unknown_session_is_idempotent() {
        let registry = RdpRegistry::new();
        assert!(registry.close(42).await.is_ok());
        assert!(registry.close(42).await.is_ok());
        assert!(!registry.is_alive(42));
        assert!(registry.frame(42).is_none());
    }
}
