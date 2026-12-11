//! 远程会话命令：持久 SSH PTY 终端与 RDP 图形桌面（画面/剪贴板/声音 Channel 与键鼠注入）。
//!
//! 持久终端（PTY）由 `ssh_pty` 维护，RDP 的画面与输入由 `rdp` 维护。
//! 键鼠注入走 `RdpInputEvent`，与 AI 侧 `remote_rdp_input` 共用同一段业务。

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use smartlink_app::Core;
use smartlink_core::remote::input::RdpInputEvent;
use smartlink_core::remote::rdp::RdpClipboardPayload;
use smartlink_core::remote::rdp_registry::RdpStreamKind;
use smartlink_core::remote::ssh_pty::{PtyStreamEvent, slice_unseen_chunk};
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId, SessionState};
use tauri::State;
use tokio::sync::broadcast::error::RecvError;
use tracing::{info, warn};

/// RDP 桌面单边像素上限；超出按畸形值拒收，避免把异常尺寸送进协议层。
const MAX_RDP_DIMENSION: u16 = 4096;

/// 派发层打开远程会话的参数键：目标主键。
const PARAM_TARGET_ID: &str = "targetId";

/// 前端使用的会话快照；字段名与 `master/src/lib/remoteApi.ts` 的
/// `RemoteSessionInfo` 一一对应，前端不解析 Rust 侧类型。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteSessionView {
    /// 会话标识，进程内唯一。
    pub session_id: u64,
    /// `ssh` 或 `rdp`。
    pub protocol: String,
    /// 目标主机原文。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 页签标题。
    pub title: String,
    /// `connecting` / `ready` / `closed` / `failed`。
    pub state: String,
    /// 创建时刻（Unix 毫秒），前端算已连接时长。
    pub started_at_ms: u64,
}

/// 列出进程内全部远程会话快照，按会话号升序。
///
/// 只读内存表与传输层存活标记，不碰数据库也不碰 socket：前端可以按需高频轮询。
/// 与派发层 `remote.session_list` 共用 `Core::remote_session_snapshot`，
/// 保证页签与 AI 工具看到同一份集合（僵尸会话标失败、过期终态被回收）。
#[tauri::command]
pub fn remote_status(state: State<'_, Arc<Core>>) -> Vec<RemoteSessionView> {
    state
        .remote_session_snapshot()
        .into_iter()
        .map(|info| RemoteSessionView {
            session_id: info.id.get(),
            protocol: info.protocol.as_str().to_owned(),
            host: info.host,
            port: info.port,
            title: info.title,
            state: info.state.as_str().to_owned(),
            started_at_ms: info.started_at_ms,
        })
        .collect()
}

// ---- 会话生命周期（M2 后半）：SSH PTY 终端 / RDP 画面与键鼠 ----
//
// 契约以 `master/src/lib/remoteApi.ts` 为准：open 只回 sessionId 数字，
// close 幂等，SSH/RDP 音视频与画面全部走 Tauri 2 Channel 原始二进制流。
// 命令层不复制业务规则，只做参数装配、状态机落点与错误码整形。

/// 派发层里打开 SSH PTY 会话的命令名；默认行列数与 SFTP 登记都在那边。
const COMMAND_SSH_OPEN: &str = "remote.ssh_open";
/// 派发层里打开 RDP 图形桌面的命令名；默认尺寸与口令取值都在那边。
const COMMAND_RDP_OPEN: &str = "remote.rdp_open";

/// 参数校验失败统一前缀。
fn invalid_args(reason: &str) -> String {
    format!("INVALID_ARGS: {reason}")
}

/// 按已存目标建会话；成功只回 sessionId 数字（前端契约 `open: Promise<number>`）。
///
/// 只做「查协议 → 选命令 → 转派发层」三步：目标读取、口令取值、建连、SFTP 登记
/// 与 `touch` 都在 `app/src/core/dispatch/remote{,_rdp}.rs`，与 AI 工具共用一份实现。
#[tauri::command]
pub async fn remote_open(state: State<'_, Arc<Core>>, target_id: i64) -> Result<u64, String> {
    let target = state
        .get_remote_target(target_id)
        .await
        .map_err(|error| format!("DATABASE: 读取远程目标失败：{error}"))?
        .ok_or_else(|| format!("NOT_FOUND: 远程目标 {target_id} 不存在"))?;

    // 命令名按协议二选一；协议校验在派发层会再核一次，这里只负责选对入口。
    let command = match target.protocol {
        RemoteProtocol::Ssh => COMMAND_SSH_OPEN,
        RemoteProtocol::Rdp => COMMAND_RDP_OPEN,
    };
    let mut params = serde_json::Map::new();
    params.insert(PARAM_TARGET_ID.to_owned(), serde_json::json!(target_id));

    let out = crate::commands::dispatcher(&state)
        .dispatch(crate::commands::session_command(command, params))
        .await
        .map_err(crate::commands::to_command_error)?;

    // 派发层两种协议都回 `{ sessionId, host, port, username }`；
    // 前端契约只要数字，这里取不到就是回包漂移，必须报错而不是回 0。
    out.get("sessionId")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| format!("SERIALIZE_FAILED: 派发层回包缺少数字 sessionId：{out}"))
}

/// 主动断开会话；会话已经不在表里时幂等返回 `Ok(())`。
///
/// SSH 关 PTY、RDP 关连接表（两者内部都幂等）；关闭失败只记日志，不把 close 变成错误——
/// 否则前端重试关闭会一直报错，而实际上连接可能已经断了。
#[tauri::command]
pub async fn remote_close(state: State<'_, Arc<Core>>, session_id: u64) -> Result<(), String> {
    let id = RemoteSessionId(session_id);
    let Some(info) = state.remote.get(id) else {
        return Ok(());
    };
    if matches!(info.protocol, RemoteProtocol::Ssh)
        && let Err(error) = state.remote_pty.close(session_id).await
    {
        warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SSH PTY 会话失败");
    }
    // SFTP 是独立连接，必须单独收尾；close 对未打开会话幂等。
    if matches!(info.protocol, RemoteProtocol::Ssh)
        && let Err(error) = state.remote_sftp.close(id).await
    {
        warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SFTP 会话失败");
    }
    // RDP 关闭失败也只记日志：close 的语义是「尽量收尾」，前端重试关闭
    // 不该一直报错，而连接表本身对未知会话已经幂等。
    if matches!(info.protocol, RemoteProtocol::Rdp)
        && let Err(error) = state.remote_rdp.close(session_id).await
    {
        warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 RDP 会话失败");
    }
    state.remote.set_state(id, SessionState::Closed);
    Ok(())
}

/// 写 SSH 终端输入；直接接受 UTF-8 原文，省去 Base64 编解码开销。
#[tauri::command]
pub async fn remote_ssh_write_utf8(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    data: String,
) -> Result<(), String> {
    if data.is_empty() {
        return Ok(());
    }
    state.remote_pty.write(session_id, data.as_bytes()).await.map_err(|error| error.to_string())
}

/// 订阅 SSH PTY 原始字节推送流（Tauri Channel 二进制流）。
///
/// 先把 `from_cursor` 之后已在内存窗口里的历史分块按序发出，再持续转发实时广播；
/// 同会话重复订阅会经代次信号自动结束旧推送任务，前端卸载通道或远端关闭时自然退出。
#[tauri::command]
pub async fn remote_ssh_attach(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    from_cursor: Option<u64>,
    on_output: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Ssh) {
        return Err(invalid_args("该会话不是 SSH，终端推送通道只服务 SSH PTY"));
    }
    if info.state == SessionState::Connecting {
        return Err(format!("SSH_CONNECTING: SSH 会话 {session_id} 正在建立中，请稍后重试"));
    }

    let start_cursor = from_cursor.unwrap_or(0);
    let subscription = state.remote_pty.subscribe(session_id, start_cursor).map_err(|error| {
        warn!(target: REMOTE_LOG_TARGET, session_id, %error, "SSH PTY 输出推送通道挂接失败");
        error.to_string()
    })?;
    info!(
        target: REMOTE_LOG_TARGET,
        session_id,
        start_cursor,
        backlog_chunks = subscription.backlog.len(),
        closed = subscription.closed,
        "SSH PTY 输出推送通道已挂接"
    );

    let core = Arc::clone(state.inner());
    tauri::async_runtime::spawn(async move {
        let mut sent_cursor = subscription.cursor;
        let mut cancel = subscription.cancel;
        let mut receiver = subscription.receiver;

        // 先把订阅瞬间窗口内已有历史按序送给前端，确保 MOTD 与提示符不丢。
        for chunk in subscription.backlog {
            if cancel.has_changed().unwrap_or(true) {
                return;
            }
            if on_output.send(tauri::ipc::InvokeResponseBody::Raw(chunk)).is_err() {
                return;
            }
        }
        if subscription.closed {
            notify_ssh_eof(&core, session_id, &on_output);
            return;
        }

        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break,
                event = receiver.recv() => {
                    match event {
                        Ok(PtyStreamEvent::Data(chunk)) => {
                            let Some(unseen) = slice_unseen_chunk(
                                &chunk.bytes,
                                chunk.end_cursor,
                                sent_cursor,
                            ) else {
                                continue;
                            };
                            sent_cursor = chunk.end_cursor;
                            if on_output.send(tauri::ipc::InvokeResponseBody::Raw(unseen.to_vec())).is_err() {
                                break;
                            }
                        }
                        Ok(PtyStreamEvent::Closed) | Err(RecvError::Closed) => {
                            notify_ssh_eof(&core, session_id, &on_output);
                            break;
                        }
                        Err(RecvError::Lagged(skipped)) => {
                            warn!(
                                target: REMOTE_LOG_TARGET,
                                session_id,
                                skipped,
                                sent_cursor,
                                "SSH PTY 推送消费者落后，按滚动窗口回补"
                            );
                            match core.remote_pty.catch_up(session_id, sent_cursor) {
                                Ok((chunks, next_cursor)) => {
                                    sent_cursor = next_cursor;
                                    for chunk in chunks {
                                        if on_output
                                            .send(tauri::ipc::InvokeResponseBody::Raw(chunk))
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                }
                                Err(_) => {
                                    notify_ssh_eof(&core, session_id, &on_output);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    Ok(())
}

/// SSH PTY 推流自然结束时同步会话表状态并下发 0 字节 EOF 哨兵帧（WP-3.2）。
///
/// 正常数据分块在 `ssh_pty.rs` 已过滤空片，因此 0 字节 `Raw` 帧与数据流零歧义，
/// 前端收到后立即浮出「连接已断开 · 重新连接」横幅并保持回滚可读。
fn notify_ssh_eof(
    core: &Core,
    session_id: u64,
    on_output: &tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) {
    let id = RemoteSessionId(session_id);
    if let Some(info) = core.remote.get(id)
        && !info.state.is_terminal()
    {
        core.remote.set_state(id, SessionState::Failed);
    }
    let _ = on_output.send(tauri::ipc::InvokeResponseBody::Raw(Vec::new()));
}

/// 改 PTY 尺寸；参数顺序是 rows 在前、cols 在后（与前端 `sshResize` 一致）。
#[tauri::command]
pub async fn remote_ssh_resize(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    rows: u32,
    cols: u32,
) -> Result<(), String> {
    state.remote_pty.resize(session_id, rows, cols).await.map_err(|error| error.to_string())
}

/// 画面推送通道的缓冲帧数。
///
/// 渲染追不上时由注册表丢弃旧帧（下次补整屏），绝不反向阻塞会话帧泵；
/// 8 帧约等于 130 ms 的容错窗口，键盘输入与画面之间不会出现明显脱节。
const FRAME_CHANNEL_CAPACITY: usize = 8;

/// 订阅 RDP 脏矩形推送。
///
/// 前端拿到返回后即为「已挂上」，之后每帧经 `onFrame` 通道以原始二进制到达，
/// 头布局见 `core/src/remote/rdp/frame.rs` 与前端 `frameProtocol.ts`。
/// 该命令立刻返回，不持有会话：一次订阅对应一个画面窗口，窗口关闭时
/// 前端丢弃通道即可，`send` 失败会让后端任务自然退出。
#[tauri::command]
pub async fn remote_rdp_attach(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    on_frame: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，画面通道只服务图形桌面"));
    }

    // 会话刚建立、帧泵还没起来时 slot 可能已在，但订阅失败说明会话正在退出，
    // 直接报错让前端重试，避免静默挂一个永远收不到帧的通道。
    let Some(mut cancel) = state.remote_rdp.begin_stream_attach(session_id, RdpStreamKind::Frame)
    else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的画面通道不可用"));
    };
    let Some(mut receiver) = state.remote_rdp.subscribe(session_id, FRAME_CHANNEL_CAPACITY) else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的画面通道不可用"));
    };

    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break,
                next = receiver.recv() => {
                    let Some(update) = next else {
                        break;
                    };
                    let mut wire = Vec::with_capacity(update.wire_len());
                    update.to_wire(&mut wire);
                    if on_frame.send(tauri::ipc::InvokeResponseBody::Raw(wire)).is_err() {
                        // 前端窗口已销毁：及时退出，别在后台留一个空转任务。
                        break;
                    }
                }
            }
        }
    });
    Ok(())
}

/// 批量提交 RDP 键鼠事件。
///
/// 先按前端 wire 形状反序列化：事件结构不对立刻回 `INVALID_ARGS`，
/// 免得前端字段漂移被拖到真正接上 RDP 连接后才发现；校验通过后整批
/// 交给连接表，由它串行写入同一条连接。
#[tauri::command]
pub async fn remote_rdp_input(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    events: Vec<serde_json::Value>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，输入通道只服务图形桌面"));
    }
    let events = serde_json::from_value::<Vec<RdpInputEvent>>(serde_json::Value::Array(events))
        .map_err(|error| invalid_args(&format!("RDP 输入事件不合法：{error}")))?;
    state.remote_rdp.input(session_id, events).await.map_err(|error| error.to_string())
}

/// 通知后端把 RDP 桌面改成指定像素尺寸。
///
/// 前端在画布容器尺寸稳定后调用（防抖 300ms、偶数对齐）；真正的尺寸夹取与协议
/// 重排由 `RdpRegistry` 交给 `RdpConnection` 完成，这里只做参数防护与协议校验。
#[tauri::command]
pub async fn remote_rdp_resize(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    width: u16,
    height: u16,
) -> Result<(), String> {
    // 0 或超上限一律拒收：畸形尺寸要么让远端建不出桌面，要么撑爆显存。
    if width == 0 || height == 0 || width > MAX_RDP_DIMENSION || height > MAX_RDP_DIMENSION {
        return Err(invalid_args(&format!("RDP 尺寸不合法：{width}x{height}")));
    }

    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，尺寸变更只服务图形桌面"));
    }

    state.remote_rdp.resize(session_id, width, height).await.map_err(|error| error.to_string())
}

/// 剪贴板回流通道的单次等待窗口（毫秒）。
///
/// 剪贴板是低频事件，1 秒轮一眼足够；窗口太长会让「前端关闭通道」这件事
/// 迟迟才被发现，窗口太短则纯属空转。
const CLIPBOARD_WAIT_MS: u64 = 1_000;

/// 订阅 RDP 剪贴板回流（远端复制文本或文件 → 本地）。
///
/// 命令立刻返回，之后每次远端复制文本或完成文件暂存后经 `on_payload` 推给前端；
/// 前端关闭通道（`on_payload.send` 失败）或会话退出时任务自然结束。
#[tauri::command]
pub async fn remote_rdp_clipboard_attach(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    on_payload: tauri::ipc::Channel<RdpClipboardPayload>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，剪贴板通道只服务图形桌面"));
    }

    let Some(mut cancel) =
        state.remote_rdp.begin_stream_attach(session_id, RdpStreamKind::Clipboard)
    else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的剪贴板通道不可用"));
    };

    // State 的生命周期只有本次调用，后台任务要自己持一份 Arc。
    let core = Arc::clone(state.inner());
    info!(target: REMOTE_LOG_TARGET, session_id, "RDP 剪贴板回流通道已挂接");
    tauri::async_runtime::spawn(async move {
        let wait = Duration::from_millis(CLIPBOARD_WAIT_MS);
        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break,
                next = core.remote_rdp.next_clipboard(session_id, wait) => {
                    match next {
                        Ok(Some(payload)) => {
                            if on_payload.send(payload).is_err() {
                                // 前端窗口已销毁：及时退出，别在后台留一个空转任务。
                                break;
                            }
                        }
                        // 这段时间没有新内容：继续等，不是错误。
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    });
    Ok(())
}

/// 把本地剪贴板文本交给远端（本地复制 → 远端）。
#[tauri::command]
pub async fn remote_rdp_clipboard_set(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    text: String,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，剪贴板通道只服务图形桌面"));
    }
    state.remote_rdp.clipboard(session_id, text).await.map_err(|error| error.to_string())
}

/// 把本地剪贴板文件路径列表交给远端（本地文件复制 → 远端资源管理器粘贴）。
#[tauri::command]
pub async fn remote_rdp_clipboard_set_files(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    paths: Vec<String>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，剪贴板通道只服务图形桌面"));
    }
    state.remote_rdp.clipboard_files(session_id, paths).await.map_err(|error| error.to_string())
}

/// 声音回流通道的单次等待窗口（毫秒）。
///
/// 远端按约 10~30 ms 一块推 PCM，200 ms 窗口在停止播放时能很快发现通道关闭，
/// 播放中又几乎不会空转；比帧通道短，因为它不承载交互，晚一点没有感知。
const AUDIO_WAIT_MS: u64 = 200;

/// 订阅 RDP 声音回流（远端播放 → 本地扬声器）。
///
/// 每块带 8 字节格式头 + 协商出的 PCM16 数据（支持 8–192 kHz / 1–8 声道）以原始二进制推给前端；
/// 解码、排队与静音都在前端 `AudioContext`，后端不碰声卡。前端关闭通道或会话退出时任务自然结束。
#[tauri::command]
pub async fn remote_rdp_audio_attach(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    on_audio: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，声音通道只服务图形桌面"));
    }

    let Some(mut cancel) = state.remote_rdp.begin_stream_attach(session_id, RdpStreamKind::Audio)
    else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的声音通道不可用"));
    };

    // State 的生命周期只有本次调用，后台任务要自己持一份 Arc。
    let core = Arc::clone(state.inner());
    info!(target: REMOTE_LOG_TARGET, session_id, "RDP 声音回流通道已挂接");
    tauri::async_runtime::spawn(async move {
        let wait = Duration::from_millis(AUDIO_WAIT_MS);
        let mut logged_first = false;
        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break,
                next = core.remote_rdp.next_audio(session_id, wait) => {
                    match next {
                        Ok(Some(block)) => {
                            if !logged_first {
                                logged_first = true;
                                info!(
                                    target: REMOTE_LOG_TARGET,
                                    session_id,
                                    bytes = block.len(),
                                    "RDP 声音首块已转发给前端播放器"
                                );
                            }
                            if on_audio.send(tauri::ipc::InvokeResponseBody::Raw(block)).is_err() {
                                // 前端窗口已销毁：及时退出，别在后台留一个空转任务。
                                break;
                            }
                        }
                        // 这段时间没有新数据：继续等，不是错误。
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    });
    Ok(())
}
