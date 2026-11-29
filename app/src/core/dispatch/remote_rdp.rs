//! RDP 会话三命令：打开、取帧、键鼠输入。
//!
//! 单独成文件是因为 `remote.rs` 已到行数上限，新命令一律另起小文件；
//! SSH 的打开与读写仍留在 `remote.rs`，这里只服务图形桌面。三条命令同时
//! 给 AI 工具层与 Tauri 命令层使用，规则只有一份。

use std::cell::RefCell;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use smartlink_core::ai::types::ToolError;
use smartlink_core::image_encode::{DEFAULT_JPEG_QUALITY, MAX_JPEG_QUALITY, MIN_JPEG_QUALITY};
use smartlink_core::remote::input::RdpInputEvent;
use smartlink_core::remote::rdp::RdpConnectOptions;
use smartlink_core::remote::rdp_registry::{RDP_FRAME_PENDING, encode_frame_jpeg_into};
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId, SessionState};

use super::Core;
use super::remote::{db_error, opt_i64, opt_str, opt_u16, req_u64};

/// RDP 端口合法区间与惯例默认值：0 无意义，65536 越界；Windows 远程桌面默认 3389。
const MIN_PORT: u16 = 1;
const MAX_PORT: u16 = 65535;
const DEFAULT_RDP_PORT: u16 = 3389;

/// 桌面尺寸闭区间：0 让远端建不出桌面，4096 是 GUI 与工具层共用的单边上限。
const MIN_DIMENSION: u16 = 1;
const MAX_DIMENSION: u16 = 4096;
/// 未指定尺寸时的默认桌面大小，与 GUI 命令层口径一致。
const DEFAULT_WIDTH: u16 = 1280;
const DEFAULT_HEIGHT: u16 = 720;

/// 目标 id 与会话号都从 1 开始；0 保留为「未分配」哨兵，避免误命中空行。
const MIN_TARGET_ID: i64 = 1;
const MIN_SESSION_ID: u64 = 1;

thread_local! {
    /// 阻塞线程池里每个工作线程复用的 JPEG 输出缓冲。
    ///
    /// `spawn_blocking` 的工作线程长期存活，槽位里最多留一帧 JPEG（1080p 约
    /// 0.2–0.6 MB），远小于原先每帧 6 MB 的 RGB 暂存；换来的是不再每帧重新
    /// 扩容。这里不预分配容量，首帧自然长到位后一直复用。
    static JPEG_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// 打开一条 RDP 会话，回包必带数字 `sessionId`。
///
/// 支持两种入参形态：已保存目标的 `targetId`（别名 `id`），或内联
/// `host` / `port` / `username` / 口令。口令优先级与 SSH 一致：
/// 内联 `password` > 内联 `credentialRef` > 目标自带的引用。
pub(super) async fn rdp_open(core: &Core, params: &Value) -> Result<Value, ToolError> {
    tracing::info!(target: REMOTE_LOG_TARGET, command = "remote.rdp_open", "处理 RDP 会话打开命令");
    // 工具层参数名是 targetId；GUI 端历史参数名是 id，两处取到同一个值。
    let target_id = match opt_i64(params, "targetId", MIN_TARGET_ID)? {
        Some(id) => Some(id),
        None => opt_i64(params, "id", MIN_TARGET_ID)?,
    };
    let width = opt_u16(params, "width", MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_WIDTH);
    let height = opt_u16(params, "height", MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_HEIGHT);
    // 本机账号不填域；AD 账号才需要。
    let domain = opt_str(params, "domain")?.map(str::to_owned);
    let mut password = opt_str(params, "password")?.map(str::to_owned);
    let mut credential_ref = opt_str(params, "credentialRef")?.map(str::to_owned);

    // 有 targetId 时以目标簿为准，内联字段只作兜底；命中目标顺手刷新「最近使用」。
    let (host, port, username, title) = match target_id {
        Some(id) => {
            let target = core
                .remote_targets
                .get(id)
                .await
                .map_err(|error| db_error("读取远程目标", error))?
                .ok_or_else(|| ToolError::not_found(format!("远程目标 {id} 不存在")))?;
            if !matches!(target.protocol, RemoteProtocol::Rdp) {
                return Err(ToolError::invalid("该目标不是 RDP 协议"));
            }
            credential_ref = credential_ref.or_else(|| target.credential_ref.clone());
            // 刷新失败不该挡住建连。
            if let Err(error) = core.remote_targets.touch(id).await {
                tracing::warn!(target: REMOTE_LOG_TARGET, %error, "刷新远程目标最近使用时间失败");
            }
            let title = if target.title.trim().is_empty() {
                format!("{}@{}", target.username, target.host)
            } else {
                target.title
            };
            (target.host, target.port, target.username, title)
        }
        None => {
            let host = opt_str(params, "host")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("缺少 `targetId`，也没有内联的 `host`"))?;
            let username = opt_str(params, "username")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("内联连接必须提供 `username`"))?;
            let port = opt_u16(params, "port", MIN_PORT, MAX_PORT)?.unwrap_or(DEFAULT_RDP_PORT);
            let title = format!("{username}@{host}");
            (host, port, username, title)
        }
    };

    // 口令优先级：内联 `password` > 内联 `credentialRef` > 目标自带的引用。
    let password = match password.take() {
        Some(secret) => secret,
        None => {
            let reference = credential_ref.ok_or_else(|| {
                ToolError::invalid("缺少口令：请提供 `password` 或 `credentialRef`")
            })?;
            core.remote_vault
                .get(&reference)
                .await
                .map_err(|error| db_error("读取远程凭据", error))?
                .ok_or_else(|| ToolError::not_found("凭据保险箱里找不到该目标的口令"))?
                .to_string()
        }
    };

    // 同一目标已在连接或已就绪时直接复用：Windows 单会话版 RDP 会把同账号的
    // 第二次连接当作「另一用户登入」，先连的那条会被服务端强行断开，前端表现
    // 为画面还停在最后一帧、键鼠全部无响应。复用判断放在分配会话号之前，
    // 命中就回原来的 id，既不新建传输，也不触发服务端互踢。
    // 会话状态是懒对账的：帧泵标死后要等前端轮询 `remote_session_snapshot`
    // 才会落到 `Failed`。复用判断不能只看状态字，否则会把一条已经死掉的会话
    // 原样交回去——前端拿到旧 id 不再建连，画面就永远停在最后一帧。
    // `Connecting` 时注册表槽位可能还没插入（open 先建连后插表），按存活处理；
    // `Ready` 必须同时满足注册表 alive，才允许复用。
    let existing = core.remote.list().into_iter().find(|info| {
        info.protocol == RemoteProtocol::Rdp
            && info.port == port
            && info.host.eq_ignore_ascii_case(&host)
            && match info.state {
                SessionState::Connecting => true,
                SessionState::Ready => core.remote_rdp.is_alive(info.id.get()),
                SessionState::Closed | SessionState::Failed => false,
            }
    });
    if let Some(info) = existing {
        tracing::info!(
            target: REMOTE_LOG_TARGET,
            session_id = info.id.get(),
            host = %host,
            port,
            state = info.state.as_str(),
            "RDP 目标已连接，复用现有会话"
        );
        return Ok(json!({
            "sessionId": info.id.get(),
            "host": host,
            "port": port,
            "username": username,
            "reused": true
        }));
    }

    let session = core.remote.allocate(RemoteProtocol::Rdp, host.clone(), port, title);
    let session_id = session.get();
    let options = RdpConnectOptions {
        host: host.clone(),
        port,
        username: username.clone(),
        password,
        domain,
        width,
        height,
    };
    if let Err(error) = core.remote_rdp.open(session_id, options).await {
        // 建连失败必须把状态推到 Failed，否则前端会一直停在「连接中」。
        core.remote.set_state(session, SessionState::Failed);
        return Err(ToolError::api(error.code(), format!("RDP 建连失败：{error}")));
    }
    core.remote.set_state(session, SessionState::Ready);
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, host = %host, port, "RDP 会话已就绪");
    Ok(json!({ "sessionId": session_id, "host": host, "port": port, "username": username }))
}

/// 取最新一帧并编成 JPEG base64。
///
/// 用 `peek_frame` 而不是 `frame`：GUI 的取帧游标归前端轮询所有，AI 只看
/// 当前画面，不能把前端该拿的那一帧吃掉。还没收到第一帧时原样透出
/// `RDP_FRAME_PENDING`，调用方应当稍后重试而不是把步骤判死。
pub(super) async fn rdp_frame(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let quality =
        opt_u16(params, "quality", u16::from(MIN_JPEG_QUALITY), u16::from(MAX_JPEG_QUALITY))?
            .map(|value| u8::try_from(value).unwrap_or(DEFAULT_JPEG_QUALITY))
            .unwrap_or(DEFAULT_JPEG_QUALITY);
    let info = core
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| ToolError::not_found(format!("远程会话 {session_id} 不存在")))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(ToolError::invalid("该会话不是 RDP，画面通道只服务图形桌面"));
    }
    let Some(frame) = core.remote_rdp.peek_frame(session_id) else {
        return Err(ToolError::api(
            RDP_FRAME_PENDING,
            format!("RDP 会话 {session_id} 还没有收到第一帧，稍后重试"),
        ));
    };
    let width = frame.width;
    let height = frame.height;
    let sequence = frame.sequence;
    // JPEG 编码是纯 CPU 活，放阻塞线程池，避免 720p 一帧把 IPC 运行时卡住。
    // 编码与 base64 都在同一个工作线程里完成，输出缓冲按线程复用，不每帧重新分配。
    let (base64, jpeg_bytes) = tokio::task::spawn_blocking(move || {
        JPEG_OUT.with(|slot| {
            let mut slot = slot.borrow_mut();
            encode_frame_jpeg_into(&frame, quality, &mut slot)?;
            let jpeg_bytes = slot.len();
            Ok::<(String, usize), String>((BASE64.encode(&*slot), jpeg_bytes))
        })
    })
    .await
    .map_err(|error| ToolError::api("RDP_ENCODE_FAILED", format!("帧编码任务异常退出：{error}")))?
    .map_err(|error| ToolError::api("RDP_ENCODE_FAILED", format!("帧编码失败：{error}")))?;
    tracing::debug!(
        target: REMOTE_LOG_TARGET,
        session_id,
        sequence,
        bytes = jpeg_bytes,
        "RDP 取帧"
    );
    Ok(json!({
        "mime": "image/jpeg",
        "base64": base64,
        "width": width,
        "height": height,
        "sequence": sequence,
    }))
}

/// 向已打开的 RDP 会话批量投递键鼠事件。
///
/// 会话存在性与协议校验在 `remote::rdp_input` 里统一做，这里只负责把
/// JSON 事件反序列化成带类型的 `RdpInputEvent`，字段漂移在入口就报错。
pub(super) async fn rdp_input(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let raw =
        params.get("events").cloned().ok_or_else(|| ToolError::invalid("缺少数组参数 `events`"))?;
    let events = serde_json::from_value::<Vec<RdpInputEvent>>(raw)
        .map_err(|error| ToolError::invalid(format!("RDP 输入事件不合法：{error}")))?;
    if events.is_empty() {
        return Err(ToolError::invalid("`events` 不能为空数组"));
    }
    super::remote::rdp_input(core, session_id, events).await
}
