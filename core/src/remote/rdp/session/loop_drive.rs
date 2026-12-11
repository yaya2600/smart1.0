//! RDP 会话主循环、独立写任务、脏矩形提取与 `ActiveStageOutput` 分派。
//!
//! 本模块保证三项实时性与健壮性红线：
//! 1. 定时节拍（CLIPRDR 超时 / 缩放重试）使用循环外 `tokio::time::interval`，
//!    不因高频 PDU 重置而饿死；
//! 2. 帧通道满丢弃增量脏矩形时置位 `force_full_frame`，下一帧自动发整屏修复画面；
//! 3. 退出写排空上限 `WRITER_DRAIN_TIMEOUT = 250ms`（低于 `CLOSE_JOIN_TIMEOUT = 500ms`），
//!    并监听 `close_rx` 取消信号确保卡顿会话快速退出。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, trace, warn};

use ironrdp_cliprdr::CliprdrClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_pdu::input::mouse::PointerFlags;
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite, split_tokio_framed};

use super::super::clipboard::ClipboardBackend;
use super::super::frame::{
    BYTES_PER_PIXEL, DirtyArea, FrameUpdate, RectFormat, RectPayload, next_sequence,
};
use super::super::pointer::{RdpCursorBitmap, RdpPointer};
use super::channels::{drive_cliprdr_timeouts, flush_cliprdr_actions, flush_pending_resize};
use super::handshake::reactivate_stage;
use super::{
    LoopControl, PendingResize, SessionCommand, SessionRuntime, SessionWriter, WRITE_TIMEOUT,
    wait_for_close,
};
use crate::remote::REMOTE_LOG_TARGET;

/// 等待重发缩放请求的轮询节拍。
const RESIZE_RETRY_TICK: Duration = Duration::from_millis(500);

/// 剪贴板超时的驱动节拍（1 秒一次，推动 `CliprdrClient::drive_timeouts`）。
const CLIPRDR_RETRY_TICK: Duration = Duration::from_secs(1);

/// 写队列容量：写任务独立后，主循环只投递不等待。
/// 64 个待发 PDU 足够覆盖输入突发；真排满说明对端长期不读，直接判会话失效。
const WRITE_QUEUE_CAPACITY: usize = 64;

/// 会话退出前等待写队列排空的时间：严格低于 `CLOSE_JOIN_TIMEOUT`（500 ms），
/// 保证关闭 PDU 有机会写出的同时不让上层关闭超时遗留游离 OS 线程。
pub(super) const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// 会话主循环：单写者 + 单读者，命令、协议数据、取消信号与定时节拍在 `select!` 里并发驱动。
pub(crate) async fn run(runtime: SessionRuntime) {
    let SessionRuntime {
        connection,
        framed,
        input_fastpath,
        sequence,
        alive,
        mut close_rx,
        width,
        height,
        mut cmd_rx,
        frame_tx,
        pointer_tx,
        host,
    } = runtime;

    // 重建激活需要重新跑一遍能力交换；工厂在握手阶段已捕获通道 id 与连接配置，克隆一份留在循环里。
    let activation_factory = connection.activation_factory.clone();

    let (mut reader, writer) = split_tokio_framed(framed);

    // 写半部交给独立任务：主循环只投递字节，绝不在 `write_all` 上 await。
    let (writer_tx, writer_rx) = mpsc::channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
    let mut writer_task = tokio::spawn(write_task(writer, writer_rx, host.clone()));

    let desktop = connection.desktop_size;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, desktop.width, desktop.height);

    let mut stage = ActiveStageBuilder {
        static_channels: connection.static_channels,
        user_channel_id: connection.user_channel_id,
        io_channel_id: connection.io_channel_id,
        message_channel_id: connection.message_channel_id,
        share_id: connection.share_id,
        compression_type: connection.compression_type,
        enable_server_pointer: connection.enable_server_pointer,
        pointer_software_rendering: connection.pointer_software_rendering,
    }
    .build();

    let mut outbox: VecDeque<Vec<u8>> = VecDeque::new();
    let mut closing = false;
    let mut pending_reactivate = false;
    let mut last_pointer_fingerprint: Option<u64> = None;
    let mut pending_resize: Option<PendingResize> = None;
    // 帧通道满丢弃增量脏矩形或刚重建激活时置真，强制下一帧下发整屏补齐。
    let mut force_full_frame = false;

    // 在循环外建立 interval，避免 select! 每次收包重建 sleep 导致 CLIPRDR 超时与缩放重试饿死。
    let mut cliprdr_tick = tokio::time::interval(CLIPRDR_RETRY_TICK);
    cliprdr_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut resize_tick = tokio::time::interval(RESIZE_RETRY_TICK);
    resize_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        if !closing && (!alive.load(Ordering::Relaxed) || *close_rx.borrow()) {
            enqueue_graceful_shutdown(
                &mut stage,
                &image,
                &sequence,
                &frame_tx,
                &mut outbox,
                &host,
                &pointer_tx,
                &mut last_pointer_fingerprint,
                &mut force_full_frame,
                &mut pending_reactivate,
            );
            closing = true;
        }

        // 剪贴板意图统一在这里落地：上一轮读包/输入/命令产生的标志，本轮开头转成 SVC 消息。
        flush_cliprdr_actions(&mut stage, &mut outbox, &host);

        if !drain_outbox(&mut outbox, &writer_tx, &host) {
            break;
        }
        if closing {
            break;
        }

        // 服务端要求重建激活时先把整个序列跑完，再继续读数据；
        // 序列会更换 share_id 与桌面尺寸，图像缓冲必须一起换掉。
        if pending_reactivate {
            pending_reactivate = false;
            match reactivate_stage(
                &mut reader,
                &writer_tx,
                &activation_factory,
                &mut stage,
                &width,
                &height,
                &mut close_rx,
                &host,
            )
            .await
            {
                Ok(new_image) => {
                    image = new_image;
                    force_full_frame = true;
                    if let Some(request) = pending_resize.as_ref()
                        && request.width == width.load(Ordering::SeqCst)
                        && request.height == height.load(Ordering::SeqCst)
                    {
                        info!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            width = request.width,
                            height = request.height,
                            "RDP 缩放已生效，清空排队请求"
                        );
                        pending_resize = None;
                    }
                }
                Err(()) => break,
            }
        }

        tokio::select! {
            // 外部关闭取消信号：即使 cmd_tx 满或对端静默也能立刻醒来收尾。
            _ = wait_for_close(&mut close_rx), if !closing => {
                info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话收到关闭取消信号");
            }
            // 写任务挂了（超时/断连）也必须立刻退出：只靠读事件可能永远等不到。
            _ = writer_tx.closed() => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 写任务已退出，会话终止"
                );
                break;
            }
            command = cmd_rx.recv() => {
                log_received_command(&command, &host);
                match command {
                    Some(SessionCommand::Input(events)) => {
                        if !input_fastpath {
                            debug!(
                                target: REMOTE_LOG_TARGET,
                                host = %host,
                                count = events.len(),
                                "服务端未通告 FastPath 输入能力，输入已丢弃"
                            );
                            continue;
                        }
                        match stage.process_fastpath_input(&mut image, &events) {
                            Ok(outputs) => {
                                log_applied_fastpath_input(&events, outputs.len(), &host);
                                let damage = stage.take_damage_regions();
                                match dispatch_outputs(
                                    outputs,
                                    &image,
                                    &sequence,
                                    &frame_tx,
                                    &mut outbox,
                                    &host,
                                    &pointer_tx,
                                    &mut last_pointer_fingerprint,
                                    &damage,
                                    &mut force_full_frame,
                                ) {
                                    LoopControl::Stop => break,
                                    LoopControl::Reactivate => pending_reactivate = true,
                                    LoopControl::Continue => {}
                                }
                            }
                            Err(error) => {
                                warn!(
                                    target: REMOTE_LOG_TARGET,
                                    host = %host,
                                    %error,
                                    "RDP 处理输入失败"
                                );
                            }
                        }
                    }
                    Some(SessionCommand::Resize { width, height }) => {
                        pending_resize = Some(PendingResize::new(width, height));
                        if flush_pending_resize(&mut stage, &mut pending_resize, &mut outbox, &host) {
                            pending_resize = None;
                        }
                    }
                    Some(SessionCommand::Close) => {
                        enqueue_graceful_shutdown(
                            &mut stage,
                            &image,
                            &sequence,
                            &frame_tx,
                            &mut outbox,
                            &host,
                            &pointer_tx,
                            &mut last_pointer_fingerprint,
                            &mut force_full_frame,
                            &mut pending_reactivate,
                        );
                        closing = true;
                    }
                    Some(SessionCommand::ClipboardText(text)) => {
                        if let Some(client) = stage.get_svc_processor_mut::<CliprdrClient>()
                            && let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>()
                        {
                            backend.set_local_text(text);
                        }
                    }
                    Some(SessionCommand::ClipboardFiles(paths)) => {
                        if let Some(client) = stage.get_svc_processor_mut::<CliprdrClient>()
                            && let Some(backend) = client.downcast_backend_mut::<ClipboardBackend>()
                        {
                            backend.set_local_files(paths);
                        }
                    }
                    None => {
                        closing = true;
                    }
                }
            }
            pdu = reader.read_pdu() => {
                match pdu {
                    Ok((action, payload)) => {
                        let received_at = reader.last_read_at();
                        match stage.process(&mut image, action, &payload, received_at) {
                            Ok(outputs) => {
                                let damage = stage.take_damage_regions();
                                match dispatch_outputs(
                                    outputs,
                                    &image,
                                    &sequence,
                                    &frame_tx,
                                    &mut outbox,
                                    &host,
                                    &pointer_tx,
                                    &mut last_pointer_fingerprint,
                                    &damage,
                                    &mut force_full_frame,
                                ) {
                                    LoopControl::Stop => break,
                                    LoopControl::Reactivate => pending_reactivate = true,
                                    LoopControl::Continue => {}
                                }
                                if pending_resize.is_some()
                                    && flush_pending_resize(
                                        &mut stage,
                                        &mut pending_resize,
                                        &mut outbox,
                                        &host,
                                    )
                                {
                                    pending_resize = None;
                                }
                            }
                            Err(error) => {
                                warn!(
                                    target: REMOTE_LOG_TARGET,
                                    host = %host,
                                    %error,
                                    "RDP 处理协议数据失败，会话终止"
                                );
                                break;
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                        info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 对端关闭连接");
                        break;
                    }
                    Err(error) => {
                        warn!(
                            target: REMOTE_LOG_TARGET,
                            host = %host,
                            %error,
                            "RDP 读取失败，会话终止"
                        );
                        break;
                    }
                }
            }
            _ = cliprdr_tick.tick(), if !closing => {
                drive_cliprdr_timeouts(&mut stage, &mut outbox, &host);
                flush_cliprdr_actions(&mut stage, &mut outbox, &host);
            }
            _ = resize_tick.tick(), if pending_resize.is_some() => {
                if flush_pending_resize(&mut stage, &mut pending_resize, &mut outbox, &host) {
                    pending_resize = None;
                }
            }
        }
    }

    // 先丢弃发送端，让写任务在 WRITER_DRAIN_TIMEOUT 内把最后一批（含关闭 PDU）写完再退出。
    drop(writer_tx);
    match tokio::time::timeout(WRITER_DRAIN_TIMEOUT, &mut writer_task).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => debug!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            %error,
            "RDP 写任务异常结束"
        ),
        Err(_) => {
            warn!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                drain_ms = WRITER_DRAIN_TIMEOUT.as_millis() as u64,
                "RDP 写任务排空超时，强制中止"
            );
            writer_task.abort();
        }
    }

    alive.store(false, Ordering::SeqCst);
    info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话任务退出");
}

/// 生成优雅关闭 PDU 并排进 `outbox`。
#[allow(clippy::too_many_arguments)]
fn enqueue_graceful_shutdown(
    stage: &mut ironrdp_session::ActiveStage,
    image: &DecodedImage,
    sequence: &AtomicU64,
    frame_tx: &mpsc::Sender<FrameUpdate>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
    pointer_tx: &mpsc::Sender<RdpPointer>,
    pointer_fingerprint: &mut Option<u64>,
    force_full_frame: &mut bool,
    pending_reactivate: &mut bool,
) {
    match stage.graceful_shutdown() {
        Ok(outputs) => {
            let damage = stage.take_damage_regions();
            if let LoopControl::Reactivate = dispatch_outputs(
                outputs,
                image,
                sequence,
                frame_tx,
                outbox,
                host,
                pointer_tx,
                pointer_fingerprint,
                &damage,
                force_full_frame,
            ) {
                *pending_reactivate = true;
            }
        }
        Err(error) => debug!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            %error,
            "RDP 关闭 PDU 生成失败"
        ),
    }
}

/// 将 `outbox` 非阻塞投递给独立写任务；返回 `false` 表示写队列满或写任务已退出。
fn drain_outbox(
    outbox: &mut VecDeque<Vec<u8>>,
    writer_tx: &mpsc::Sender<Vec<u8>>,
    host: &str,
) -> bool {
    while let Some(bytes) = outbox.pop_front() {
        match writer_tx.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    capacity = WRITE_QUEUE_CAPACITY,
                    "RDP 写队列已满，对端疑似停止读取，会话终止"
                );
                return false;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                warn!(target: REMOTE_LOG_TARGET, host = %host, "RDP 写任务已退出，会话终止");
                return false;
            }
        }
    }
    true
}

/// 记录主循环收到的命令：高频输入降 debug，生命周期命令保留 INFO。
fn log_received_command(command: &Option<SessionCommand>, host: &str) {
    match command {
        Some(SessionCommand::Input(events)) => {
            debug!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                events = events.len(),
                "RDP 会话收到输入命令"
            );
        }
        Some(SessionCommand::Resize { width, height }) => {
            info!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                width,
                height,
                "RDP 会话收到缩放命令"
            );
        }
        Some(SessionCommand::ClipboardText(text)) => {
            info!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                bytes = text.len(),
                "RDP 会话收到剪贴板文本推送命令"
            );
        }
        Some(SessionCommand::ClipboardFiles(paths)) => {
            info!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                count = paths.len(),
                "RDP 会话收到剪贴板文件推送命令"
            );
        }
        Some(SessionCommand::Close) => {
            info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话收到关闭命令");
        }
        None => {
            info!(target: REMOTE_LOG_TARGET, host = %host, "RDP 会话命令通道已关闭");
        }
    }
}

/// 记录已应用的 FastPath 输入：点击/松键/异常零输出打 INFO，纯移动降 debug。
fn log_applied_fastpath_input(events: &[FastPathInputEvent], output_count: usize, host: &str) {
    let mut press = false;
    let mut release = false;
    let mut pointer_x = None;
    let mut pointer_y = None;
    let mut pointer_flags: Option<u16> = None;
    for event in events {
        let FastPathInputEvent::MouseEvent(pdu) = event else {
            continue;
        };
        if !pdu.flags.intersects(
            PointerFlags::LEFT_BUTTON
                | PointerFlags::RIGHT_BUTTON
                | PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
        ) {
            continue;
        }
        if pdu.flags.contains(PointerFlags::DOWN) {
            press = true;
        } else {
            release = true;
        }
        if pointer_flags.is_none() {
            pointer_x = Some(pdu.x_position);
            pointer_y = Some(pdu.y_position);
            pointer_flags = Some(pdu.flags.bits());
        }
    }
    if press || release || output_count == 0 {
        info!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            events = events.len(),
            outputs = output_count,
            press,
            release,
            x = pointer_x,
            y = pointer_y,
            flags = pointer_flags,
            "RDP FastPath 输入已应用"
        );
    } else {
        debug!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            events = events.len(),
            outputs = output_count,
            "RDP FastPath 输入已应用"
        );
    }
}

/// 独立写任务：独占写半部，按 FIFO 把字节写上线。
async fn write_task(mut writer: SessionWriter, mut rx: mpsc::Receiver<Vec<u8>>, host: String) {
    let mut written_pdus: u64 = 0;
    let mut written_bytes: u64 = 0;
    while let Some(bytes) = rx.recv().await {
        let size = bytes.len();
        match tokio::time::timeout(WRITE_TIMEOUT, FramedWrite::write_all(&mut writer, &bytes)).await
        {
            Ok(Ok(())) => {
                written_pdus += 1;
                written_bytes += size as u64;
                trace!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    written_pdus,
                    written_bytes,
                    "RDP 写出 PDU"
                );
            }
            Ok(Err(error)) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    %error,
                    "RDP 写入失败，写任务退出"
                );
                return;
            }
            Err(_) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    size,
                    timeout_secs = WRITE_TIMEOUT.as_secs(),
                    "RDP 写入超时（对端停止读取），写任务退出"
                );
                return;
            }
        }
    }
    debug!(
        target: REMOTE_LOG_TARGET,
        host = %host,
        written_pdus,
        written_bytes,
        "RDP 写任务收到关闭信号，正常退出"
    );
}

/// 把本轮脏区裁成矩形负载，并返回这些矩形的并集包围盒。
///
/// 脏区为空（或 `force_full_frame` 要求整屏补齐）时退化成整屏一条 RGBA。
fn collect_damage_rects(
    image: &DecodedImage,
    damage: &[InclusiveRectangle],
) -> (DirtyArea, Vec<RectPayload>) {
    let width = image.width();
    let height = image.height();
    let stride = image.stride();
    let data = image.data();

    let mut min_x = u16::MAX;
    let mut min_y = u16::MAX;
    let mut max_x = 0u16;
    let mut max_y = 0u16;
    let mut rects: Vec<RectPayload> = Vec::new();

    for region in damage {
        if region.right < region.left || region.bottom < region.top {
            continue;
        }
        if region.left >= width || region.top >= height {
            continue;
        }
        let right = region.right.min(width.saturating_sub(1));
        let bottom = region.bottom.min(height.saturating_sub(1));
        let w = right - region.left + 1;
        let h = bottom - region.top + 1;
        let row_bytes = usize::from(w) * BYTES_PER_PIXEL;
        let mut payload = Vec::with_capacity(row_bytes * usize::from(h));
        for row in 0..usize::from(h) {
            let start = (usize::from(region.top) + row) * stride
                + usize::from(region.left) * BYTES_PER_PIXEL;
            payload.extend_from_slice(&data[start..start + row_bytes]);
        }
        min_x = min_x.min(region.left);
        min_y = min_y.min(region.top);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
        rects.push(RectPayload {
            x: region.left,
            y: region.top,
            w,
            h,
            format: RectFormat::Rgba,
            payload,
        });
    }

    if rects.is_empty() {
        let mut payload = Vec::with_capacity(stride * usize::from(height));
        payload.extend_from_slice(&data[..stride * usize::from(height)]);
        return (
            DirtyArea::full(width, height),
            vec![RectPayload {
                x: 0,
                y: 0,
                w: width,
                h: height,
                format: RectFormat::Rgba,
                payload,
            }],
        );
    }

    (DirtyArea { x: min_x, y: min_y, w: max_x - min_x + 1, h: max_y - min_y + 1 }, rects)
}

/// 发送一次图形帧更新；通道满时置位 `force_full_frame` 保证下次补发整屏。
fn emit_graphics_update(
    image: &DecodedImage,
    damage: &[InclusiveRectangle],
    sequence: &AtomicU64,
    frame_tx: &mpsc::Sender<FrameUpdate>,
    force_full_frame: &mut bool,
    host: &str,
) -> LoopControl {
    use tokio::sync::mpsc::error::TrySendError;

    let expected = image.stride() * usize::from(image.height());
    if image.data().len() < expected {
        warn!(
            target: REMOTE_LOG_TARGET,
            host = %host,
            width = image.width(),
            height = image.height(),
            bytes = image.data().len(),
            expected,
            "RDP 图像缓冲长度与桌面尺寸不符，跳过该帧"
        );
        return LoopControl::Continue;
    }
    let frame_sequence = next_sequence(sequence.fetch_add(1, Ordering::SeqCst));
    let effective_damage: &[InclusiveRectangle] = if *force_full_frame { &[] } else { damage };
    let (damage_area, rects) = collect_damage_rects(image, effective_damage);
    let update = FrameUpdate {
        width: image.width(),
        height: image.height(),
        sequence: frame_sequence,
        damage: damage_area,
        rects,
    };
    match frame_tx.try_send(update) {
        Ok(()) => {
            *force_full_frame = false;
            LoopControl::Continue
        }
        Err(TrySendError::Full(_)) => {
            // 丢弃了增量脏矩形：必须标记整屏重发，否则下游合成缓冲会永久残留旧像素花屏。
            *force_full_frame = true;
            debug!(
                target: REMOTE_LOG_TARGET,
                host = %host,
                "RDP 帧通道已满，丢弃一次更新并标记下帧整屏补齐"
            );
            LoopControl::Continue
        }
        Err(TrySendError::Closed(_)) => LoopControl::Stop,
    }
}

/// 把 `ActiveStage` 产出的输出分派到「回写帧」或「取帧通道」。
#[allow(clippy::too_many_arguments)] // 帧泵需要就地更新多路状态；打包成结构体会把借用关系藏起来，反而更难读
fn dispatch_outputs(
    outputs: Vec<ActiveStageOutput>,
    image: &DecodedImage,
    sequence: &AtomicU64,
    frame_tx: &mpsc::Sender<FrameUpdate>,
    outbox: &mut VecDeque<Vec<u8>>,
    host: &str,
    pointer_tx: &mpsc::Sender<RdpPointer>,
    pointer_fingerprint: &mut Option<u64>,
    damage: &[InclusiveRectangle],
    force_full_frame: &mut bool,
) -> LoopControl {
    for output in outputs {
        match output {
            ActiveStageOutput::GraphicsUpdate(_) => {
                if let LoopControl::Stop =
                    emit_graphics_update(image, damage, sequence, frame_tx, force_full_frame, host)
                {
                    return LoopControl::Stop;
                }
            }
            ActiveStageOutput::ResponseFrame(bytes) => {
                if !bytes.is_empty() {
                    outbox.push_back(bytes);
                }
            }
            ActiveStageOutput::Terminate(reason) => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    reason = %reason.description(),
                    "RDP 服务端发起正常断开"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::ServerRedirection(_) => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "服务端要求重定向，本机不跟随，会话终止"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::AutoReconnectFailed => {
                warn!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "服务端拒绝自动重连，会话终止"
                );
                return LoopControl::Stop;
            }
            ActiveStageOutput::SaveSessionInfo { logon_complete } => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    logon_complete,
                    "RDP 会话信息更新"
                );
            }
            ActiveStageOutput::SessionId(session_id) => {
                info!(target: REMOTE_LOG_TARGET, host = %host, session_id, "RDP 远端会话 id");
            }
            ActiveStageOutput::LogonErrors(errors) => {
                warn!(target: REMOTE_LOG_TARGET, host = %host, ?errors, "RDP 登录告警");
            }
            ActiveStageOutput::DeactivateAll => {
                info!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    "RDP 收到 Deactivate All，准备重建激活序列"
                );
                return LoopControl::Reactivate;
            }
            ActiveStageOutput::MultitransportRequest(request) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?request,
                    "RDP 服务端请求多传输通道（本机未启用）"
                );
            }
            ActiveStageOutput::AutoDetect(request) => {
                trace!(target: REMOTE_LOG_TARGET, host = %host, ?request, "RDP 网络特征探测");
            }
            ActiveStageOutput::AutoReconnectCookie(cookie) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    ?cookie,
                    "RDP 自动重连 Cookie（本机不持久化）"
                );
            }
            ActiveStageOutput::WindowingOrders(orders) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = orders.len(),
                    "RDP 窗口订单（未启用 RAIL，忽略）"
                );
            }
            ActiveStageOutput::WindowSurfaceUpdates(updates) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = updates.len(),
                    "RDP 窗口表面更新（未启用 RAIL，忽略）"
                );
            }
            ActiveStageOutput::MonitorLayout(monitors) => {
                debug!(
                    target: REMOTE_LOG_TARGET,
                    host = %host,
                    count = monitors.len(),
                    "RDP 服务端显示器布局"
                );
            }
            ActiveStageOutput::PointerDefault => {
                *pointer_fingerprint = None;
                let _ = pointer_tx.try_send(RdpPointer::default_cursor());
            }
            ActiveStageOutput::PointerHidden => {
                *pointer_fingerprint = None;
                let _ = pointer_tx.try_send(RdpPointer::hidden());
            }
            ActiveStageOutput::PointerPosition { x, y } => {
                let _ = pointer_tx.try_send(RdpPointer::position(x, y));
            }
            ActiveStageOutput::PointerBitmap(bitmap) => {
                let Some(cursor) = RdpCursorBitmap::new(
                    bitmap.width,
                    bitmap.height,
                    bitmap.hotspot_x,
                    bitmap.hotspot_y,
                    bitmap.bitmap_data.clone(),
                ) else {
                    warn!(
                        target: REMOTE_LOG_TARGET,
                        host = %host,
                        width = bitmap.width,
                        height = bitmap.height,
                        len = bitmap.bitmap_data.len(),
                        "远端光标位图长度不符，已丢弃"
                    );
                    continue;
                };
                let fingerprint = cursor.fingerprint();
                if *pointer_fingerprint == Some(fingerprint) {
                    continue;
                }
                *pointer_fingerprint = Some(fingerprint);
                let _ = pointer_tx.try_send(RdpPointer::bitmap(Arc::new(cursor)));
            }
        }
    }

    LoopControl::Continue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_partial_frame_sets_force_full_frame_and_recovers_on_next_send() {
        let image = DecodedImage::new(PixelFormat::RgbA32, 8, 8);
        let partial_damage = [InclusiveRectangle { left: 1, top: 1, right: 2, bottom: 2 }];
        let sequence = AtomicU64::new(0);
        let (frame_tx, mut frame_rx) = mpsc::channel(1);
        let mut force_full = false;

        // 第 1 帧正常入队：保持增量矩形。
        assert!(matches!(
            emit_graphics_update(
                &image,
                &partial_damage,
                &sequence,
                &frame_tx,
                &mut force_full,
                "127.0.0.1",
            ),
            LoopControl::Continue
        ));
        assert!(!force_full);

        // 第 2 帧因通道满被丢弃：必须置位 force_full_frame。
        assert!(matches!(
            emit_graphics_update(
                &image,
                &partial_damage,
                &sequence,
                &frame_tx,
                &mut force_full,
                "127.0.0.1",
            ),
            LoopControl::Continue
        ));
        assert!(force_full, "丢弃增量帧后必须强制下一帧发整屏");

        // 消费掉积压帧后，第 3 帧即使只传入局部脏区，也必须自动升级为整屏并清位。
        let first = frame_rx.try_recv().expect("应取出首帧");
        assert!(!first.is_full_frame());
        assert!(matches!(
            emit_graphics_update(
                &image,
                &partial_damage,
                &sequence,
                &frame_tx,
                &mut force_full,
                "127.0.0.1",
            ),
            LoopControl::Continue
        ));
        assert!(!force_full, "整屏补齐送达后应复位标志");
        let recovery = frame_rx.try_recv().expect("应收到整屏补齐帧");
        assert!(recovery.is_full_frame(), "丢帧后的下一帧必须是整屏补齐");
    }

    #[test]
    fn writer_drain_timeout_fits_within_close_join_budget() {
        assert!(
            WRITER_DRAIN_TIMEOUT <= Duration::from_millis(300),
            "写排空超时必须 <= 300ms 以便落在 500ms 关闭等待预算内"
        );
    }
}
