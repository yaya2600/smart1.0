//! 远程会话命令（M2）：SSH 一次性 exec、连通性探测、持久 PTY 终端与 RDP 画面入口。
//!
//! 这两个命令都不进会话表：exec 是「建连 → 跑一条命令 → 断开」的无状态动作，
//! 探测只做 TCP 握手。真正的持久终端（PTY）与 RDP 画面在各自的会话命令里，
//! 由 `ssh_pty` / `rdp` 后端维护。
//!
//! `remote_ssh_exec` 只负责把前端参数装进会话命令信封；口令读取、协议校验、
//! 建连与「刷新最近使用」全部下沉到派发层 `remote.ssh_exec`，与 AI 工具共用
//! 同一段业务代码，避免两份实现漂移。

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use smartlink_app::Core;
use smartlink_core::database::TeamserverError;
use smartlink_core::remote::input::RdpInputEvent;
use smartlink_core::remote::rdp::RdpConnectOptions;
use smartlink_core::remote::rdp::RdpPointerKind;
use smartlink_core::remote::ssh::SshAuth;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId, SessionState};
use tauri::State;
use tokio::net::TcpStream;
use tracing::warn;

/// 连通性探测的 TCP 建连超时（秒）；只验端口可达，不握协议。
const PROBE_TIMEOUT_SECS: u64 = 5;

/// 派发层里 `remote.ssh_exec` 的命令名。
const COMMAND_SSH_EXEC: &str = "remote.ssh_exec";

/// RDP 桌面单边像素上限；超出按畸形值拒收，避免把异常尺寸送进协议层。
const MAX_RDP_DIMENSION: u16 = 4096;

/// 派发层 `remote.ssh_exec` 的参数键：目标主键。
const PARAM_TARGET_ID: &str = "targetId";
/// 派发层 `remote.ssh_exec` 的参数键：要执行的命令行原文。
const PARAM_COMMAND: &str = "command";
/// 派发层 `remote.ssh_exec` 的参数键：超时秒数（可选）。
const PARAM_TIMEOUT_SECS: &str = "timeoutSecs";

/// `remote_ssh_exec` 的返回体。
///
/// 需要 `Deserialize`：命令体已改为转调派发层，返回值是 `serde_json::Value`，
/// 这里反序列化回强类型再交给前端，保留原有的字段契约。
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshExecView {
    /// 远端退出码；`null` 表示对端没发 ExitStatus（与 0 严格区分）。
    pub exit_status: Option<u32>,
    /// 标准输出（UTF-8 有损解码）。
    pub stdout: String,
    /// 标准错误（UTF-8 有损解码）。
    pub stderr: String,
    /// 从建连到收尾的墙钟耗时（毫秒）。
    pub duration_ms: u64,
}

/// `remote_test_connection` 的返回体。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionProbeView {
    /// TCP 是否在超时内建连成功。
    pub reachable: bool,
    /// 建连耗时（毫秒）；不可达时为 `null`。
    pub latency_ms: Option<u64>,
    /// 失败原因（中文）；可达时为 `null`。
    pub error: Option<String>,
}

/// 在指定目标上执行一条命令并等它跑完。
///
/// 只做两件事：拦住空命令（省一次 IPC），把参数装成 camelCase 信封转给派发层。
/// 剩下的目标读取、协议校验、口令取值、建连与 `touch` 都在
/// `app/src/core/dispatch/remote.rs` 里，和 AI 工具走同一份实现。
#[tauri::command]
pub async fn remote_ssh_exec(
    state: State<'_, Arc<Core>>,
    target_id: i64,
    command: String,
    timeout_secs: Option<u64>,
) -> Result<SshExecView, String> {
    if command.trim().is_empty() {
        return Err("INVALID_ARGS: 命令不能为空".to_owned());
    }

    // 参数键必须与 AI 工具下发的完全一致（camelCase），否则派发层会判缺参。
    let mut params = serde_json::Map::new();
    params.insert(PARAM_TARGET_ID.to_owned(), serde_json::json!(target_id));
    params.insert(PARAM_COMMAND.to_owned(), serde_json::json!(command));
    if let Some(secs) = timeout_secs {
        params.insert(PARAM_TIMEOUT_SECS.to_owned(), serde_json::json!(secs));
    }

    let out = crate::commands::dispatcher(&state)
        .dispatch(crate::commands::session_command(COMMAND_SSH_EXEC, params))
        .await
        .map_err(crate::commands::to_command_error)?;

    serde_json::from_value::<SshExecView>(out)
        .map_err(|error| format!("SERIALIZE_FAILED: 解析 SSH 执行结果失败：{error}"))
}

/// 目标端口是否可达；SSH 与 RDP 共用同一条 TCP 探测。
#[tauri::command]
pub async fn remote_test_connection(
    state: State<'_, Arc<Core>>,
    target_id: i64,
) -> Result<ConnectionProbeView, String> {
    let target = state
        .remote_targets
        .get(target_id)
        .await
        .map_err(|error| format!("DATABASE: 读取远程目标失败：{error}"))?
        .ok_or_else(|| format!("NOT_FOUND: 远程目标 {target_id} 不存在"))?;
    let started = Instant::now();
    let connect = TcpStream::connect((target.host.as_str(), target.port));
    match tokio::time::timeout(Duration::from_secs(PROBE_TIMEOUT_SECS), connect).await {
        Ok(Ok(_stream)) => Ok(ConnectionProbeView {
            reachable: true,
            latency_ms: Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
            error: None,
        }),
        Ok(Err(error)) => Ok(ConnectionProbeView {
            reachable: false,
            latency_ms: None,
            error: Some(format!("TCP 建连失败：{error}")),
        }),
        Err(_) => Ok(ConnectionProbeView {
            reachable: false,
            latency_ms: None,
            error: Some(format!("TCP 建连超过 {PROBE_TIMEOUT_SECS} 秒")),
        }),
    }
}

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
/// 只读内存表，不碰数据库也不碰 socket：前端可以按需高频轮询刷新页签状态。
#[tauri::command]
pub fn remote_status(state: State<'_, Arc<Core>>) -> Vec<RemoteSessionView> {
    state
        .remote
        .list()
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
// close 幂等，sshRead 回 `{ data(base64), cursor }`，frame 回 ArrayBuffer
// 且空数组代表「暂无帧」而不是错误。命令层不复制业务规则，只做参数装配、
// 状态机落点与错误码整形。

/// SSH PTY 建会话时的默认列数：前端还没发 `sshResize` 前的兜底值，
/// 120×32 是 1080p 下最常用的终端尺寸。
const DEFAULT_PTY_COLS: u32 = 120;
/// 默认行数；与 [`DEFAULT_PTY_COLS`] 配对使用。
const DEFAULT_PTY_ROWS: u32 = 32;

/// RDP 建连时的初始桌面宽度（像素）。
///
/// 只是建连那一刻的会话尺寸：前端拿到首帧后按窗口大小发缩放请求，
/// 真实尺寸以 resize 为准；这里取 720p 作为通用起点，避免首帧解码开销过大。
const DEFAULT_RDP_WIDTH: u16 = 1280;
/// RDP 建连时的初始桌面高度（像素）；与 [`DEFAULT_RDP_WIDTH`] 配对使用。
const DEFAULT_RDP_HEIGHT: u16 = 720;

/// 数据库错误统一前缀，与 `commands::remote` 保持同一口径。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写远程配置失败：{error}")
}

/// 参数校验失败统一前缀。
fn invalid_args(reason: &str) -> String {
    format!("INVALID_ARGS: {reason}")
}

/// 目标不存在统一前缀：前端可以据此把目标列表刷新一次。
fn not_found(id: i64) -> String {
    format!("NOT_FOUND: 远程目标 {id} 不存在")
}

/// `remote_ssh_read` 的返回体；字段名与前端 `SshReadChunk` 一一对应。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshChunkView {
    /// 增量字节的 base64；前端 `atob` 后原样写进 xterm。
    pub data: String,
    /// 下次调用要带回来的游标；单调递增。
    pub cursor: u64,
}

/// 按已存目标建会话；成功只回 sessionId 数字（前端契约 `open: Promise<number>`）。
///
/// 口令从保险箱取出后立刻进 `SshPtyManager::open`，全程不复制成普通 `String`、
/// 不写日志；会话先登记再建连，失败时标 `Failed` 让 UI 轮询能看到明确状态，
/// 而不是无限「连接中」。
#[tauri::command]
pub async fn remote_open(state: State<'_, Arc<Core>>, target_id: i64) -> Result<u64, String> {
    let target = state
        .remote_targets
        .get(target_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| not_found(target_id))?;

    let reference =
        target.credential_ref.clone().ok_or_else(|| invalid_args("该目标尚未保存口令"))?;
    let password = state
        .remote_vault
        .get(&reference)
        .await
        .map_err(db_error)?
        .ok_or_else(|| invalid_args("该目标的口令已丢失，请重新保存"))?;

    // 标题为空时回落到 `user@host`，与目标簿列表的展示口径一致。
    let title = if target.title.trim().is_empty() {
        format!("{}@{}", target.username, target.host)
    } else {
        target.title.clone()
    };

    let session_id =
        state.remote.allocate(target.protocol, target.host.clone(), target.port, title);

    match target.protocol {
        RemoteProtocol::Ssh => {
            // 参数顺序是 cols 在前、rows 在后，别按 resize 的 rows/cols 顺序写。
            let opened = state
                .remote_pty
                .open(
                    session_id.get(),
                    &target.host,
                    target.port,
                    &target.username,
                    password.as_str(),
                    DEFAULT_PTY_COLS,
                    DEFAULT_PTY_ROWS,
                )
                .await;
            if let Err(error) = opened {
                state.remote.set_state(session_id, SessionState::Failed);
                // SshError 的 Display 已经是 `SSH_XXX: 中文原因`，直接透传。
                return Err(error.to_string());
            }
            state.remote.set_state(session_id, SessionState::Ready);
            // SFTP 与 PTY 各走一条独立 SSH 连接；凭据从保险箱取出后直接移进 SshAuth，
            // 不再复制明文。建连失败只降级文件面板，不影响已就绪的终端。
            state.remote_sftp.register_connection(
                session_id,
                target.host.clone(),
                target.port,
                target.username.clone(),
                SshAuth::Password(password),
            );
            if let Err(error) = state.remote_sftp.open(session_id).await {
                warn!(target: REMOTE_LOG_TARGET, %error, "SFTP 建连失败，仅影响文件面板");
            }
            if let Err(error) = state.remote_targets.touch(target_id).await {
                warn!(target: REMOTE_LOG_TARGET, %error, "刷新远程目标最近使用时间失败");
            }
            Ok(session_id.get())
        }
        RemoteProtocol::Rdp => {
            // 口令只在这一次建连请求里出现，不写日志也不回传前端；连接表
            // 负责建连与后续帧泵，命令层不持有长连接。
            let options = RdpConnectOptions {
                host: target.host.clone(),
                port: target.port,
                username: target.username.clone(),
                // RdpConnectOptions 需要独占 String；从 Zeroizing 显式复制一份，
                // 原本的保险箱缓冲在函数结束时照常清零。
                password: password.to_string(),
                // 本机账号不填域；域账号等前端带 domain 字段后再放开。
                domain: None,
                width: DEFAULT_RDP_WIDTH,
                height: DEFAULT_RDP_HEIGHT,
            };
            if let Err(error) = state.remote_rdp.open(session_id.get(), options).await {
                // 先留一条 Failed 记录再报错：`remote_status` 能看到这次尝试，
                // 前端不必靠 toast 猜「到底有没有建过会话」。
                state.remote.set_state(session_id, SessionState::Failed);
                // RdpError 的 Display 已经是 `RDP_XXX: 中文原因`，直接透传。
                return Err(error.to_string());
            }
            state.remote.set_state(session_id, SessionState::Ready);
            if let Err(error) = state.remote_targets.touch(target_id).await {
                warn!(target: REMOTE_LOG_TARGET, %error, "刷新远程目标最近使用时间失败");
            }
            Ok(session_id.get())
        }
    }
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

/// 按游标拉 SSH 终端增量输出。
///
/// 只做 base64 编码，不在命令层攒缓冲：游标由 `SshPtyManager` 维护，
/// 前端每秒轮询也不会重复收到旧字节。
#[tauri::command]
pub async fn remote_ssh_read(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    cursor: u64,
) -> Result<SshChunkView, String> {
    let (bytes, next_cursor) =
        state.remote_pty.read(session_id, cursor).await.map_err(|error| error.to_string())?;
    Ok(SshChunkView { data: BASE64.encode(bytes), cursor: next_cursor })
}

/// 写 SSH 终端输入；`data_base64` 是前端把 xterm 的 `onData` 结果 btoa 后的值。
#[tauri::command]
pub async fn remote_ssh_write(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    data_base64: String,
) -> Result<(), String> {
    let bytes = BASE64
        .decode(data_base64.as_bytes())
        .map_err(|error| invalid_args(&format!("终端输入不是合法 base64：{error}")))?;
    state.remote_pty.write(session_id, &bytes).await.map_err(|error| error.to_string())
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

/// 取 RDP 会话最新一帧。
///
/// 前端契约是 `Promise<ArrayBuffer>`：空数组 = 暂无帧（画布跳过重绘），
/// 非空必须是 JPEG（`RdpCanvas.tsx` 用 `new Blob(..., {type:"image/jpeg"})`）。
/// 去重由连接表完成：同一序号只回一次，轮询频率高于出帧频率时也不会重复编码。
#[tauri::command]
pub async fn remote_frame(
    state: State<'_, Arc<Core>>,
    session_id: u64,
) -> Result<tauri::ipc::Response, String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，画面通道只服务图形桌面"));
    }

    // 没有新帧就回空数组：桌面静止不是错误，前端据此跳过重绘。
    let Some(frame) = state.remote_rdp.frame(session_id) else {
        return Ok(tauri::ipc::Response::new(Vec::new()));
    };

    // JPEG 编码是纯 CPU 活，放阻塞线程池，避免一帧 720p 的编码卡住 IPC 运行时。
    // 编码入口留在 core：master 不依赖 image crate，两处读屏共用同一条编码路径。
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        smartlink_core::remote::rdp_registry::encode_frame_jpeg(
            &frame,
            smartlink_core::image_encode::DEFAULT_JPEG_QUALITY,
        )
    })
    .await
    .map_err(|error| format!("RDP_ENCODE_FAILED: 帧编码任务异常退出：{error}"))?
    .map_err(|error| format!("RDP_ENCODE_FAILED: 帧编码失败：{error}"))?;

    Ok(tauri::ipc::Response::new(bytes))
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

/// 前端看到的一次远端光标状态。
///
/// 指针位图是 ironrdp 内部类型且不可序列化，这里只传前端真正要用的三态：
/// 恢复系统光标、隐藏光标、服务端指定坐标。坐标单位为远端像素。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointerView {
    /// 光标形态：`default` / `hidden` / `position`。
    pub kind: String,
    /// 指针水平坐标（远端像素）；仅 `position` 有意义。
    pub x: u16,
    /// 指针垂直坐标（远端像素）；仅 `position` 有意义。
    pub y: u16,
}

/// 取一次远端光标状态。
///
/// 消费式读取：每次调用把最新状态取走并清空，`None` 表示这段轮询窗口内
/// 没有新事件。前端按帧轮询，本命令必须便宜——不建连、不锁会话，只读
/// 连接表里的一格状态。
#[tauri::command]
pub async fn remote_rdp_pointer(
    state: State<'_, Arc<Core>>,
    session_id: u64,
) -> Result<Option<PointerView>, String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(invalid_args("该会话不是 RDP，光标状态只服务图形桌面"));
    }

    let Some(pointer) = state.remote_rdp.pointer(session_id) else {
        return Ok(None);
    };
    // 形态到 wire 字符串的映射集中在这里，前端只认这三个值。
    let kind = match pointer.kind {
        RdpPointerKind::Default => "default",
        RdpPointerKind::Hidden => "hidden",
        RdpPointerKind::Position => "position",
    }
    .to_owned();
    Ok(Some(PointerView { kind, x: pointer.x, y: pointer.y }))
}
