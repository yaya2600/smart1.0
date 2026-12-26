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
use smartlink_core::remote::{
    REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId, RemoteSessionInfo, SessionState,
};

use super::Core;
use super::remote::{RemoteOpenView, db_error, open_view_json, opt_i64, opt_str, opt_u16, req_u64};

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

/// RDP 会话的目标来源：已保存目标主键或内联连接参数。
enum RdpTarget {
    /// 已保存的远程目标主键，以目标簿为准并刷新最近使用。
    Saved(i64),
    /// 内联连接参数，`host` / `username` 已校验非空，端口已按合法区间校验。
    Inline {
        /// 目标主机。
        host: String,
        /// 登录用户名。
        username: String,
        /// 目标端口（未给时已回落为默认 3389）。
        port: u16,
    },
}

/// 一次 RDP 会话打开请求。
struct RdpOpenRequest {
    /// 目标来源。
    target: RdpTarget,
    /// 桌面宽度（像素）。
    width: u16,
    /// 桌面高度（像素）。
    height: u16,
    /// Windows 域；本机账号为 `None`。
    domain: Option<String>,
    /// 内联口令；优先于保险箱引用。
    password: Option<String>,
    /// 内联或从目标簿取出的凭据引用。
    credential_ref: Option<String>,
}

/// 强类型 RDP 会话打开入参（`CoreCommand::RemoteRdpOpen` 与 JSON 入口共用）。
pub(super) struct RdpOpenArgs {
    /// 已保存目标主键；`None` 表示内联连接。
    pub target_id: Option<i64>,
    /// 内联连接的主机；给了 `target_id` 时忽略。
    pub host: Option<String>,
    /// 内联连接的端口；`None` 时回落 3389。
    pub port: Option<u16>,
    /// 内联连接的登录用户名；给了 `target_id` 时忽略。
    pub username: Option<String>,
    /// Windows 登录域；本机账号为 `None`。
    pub domain: Option<String>,
    /// 桌面宽度（像素）。
    pub width: u16,
    /// 桌面高度（像素）。
    pub height: u16,
    /// 内联明文口令；优先于保险箱引用。
    pub password: Option<String>,
    /// 凭据保险箱引用。
    pub credential_ref: Option<String>,
}

/// 强类型打开 RDP 会话；规则与 JSON 入口共用 [`rdp_open_request`]。
pub(super) async fn rdp_open_typed(core: &Core, args: RdpOpenArgs) -> Result<Value, ToolError> {
    tracing::info!(target: REMOTE_LOG_TARGET, command = "remote.rdp_open", "处理 RDP 会话打开命令");
    if let Some(id) = args.target_id
        && id < MIN_TARGET_ID
    {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&args.width) {
        return Err(ToolError::invalid(format!(
            "参数 `width` 必须在 {MIN_DIMENSION}..={MAX_DIMENSION} 之间"
        )));
    }
    if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&args.height) {
        return Err(ToolError::invalid(format!(
            "参数 `height` 必须在 {MIN_DIMENSION}..={MAX_DIMENSION} 之间"
        )));
    }
    let target = match args.target_id {
        Some(id) => RdpTarget::Saved(id),
        None => {
            let host = args
                .host
                .ok_or_else(|| ToolError::invalid("缺少 `targetId`，也没有内联的 `host`"))?;
            let username =
                args.username.ok_or_else(|| ToolError::invalid("内联连接必须提供 `username`"))?;
            let port = args.port.unwrap_or(DEFAULT_RDP_PORT);
            if !(MIN_PORT..=MAX_PORT).contains(&port) {
                return Err(ToolError::invalid(format!(
                    "参数 `port` 必须在 {MIN_PORT}..={MAX_PORT} 之间"
                )));
            }
            RdpTarget::Inline { host, username, port }
        }
    };
    let view = rdp_open_request(
        core,
        RdpOpenRequest {
            target,
            width: args.width,
            height: args.height,
            domain: args.domain,
            password: args.password,
            credential_ref: args.credential_ref,
        },
    )
    .await?;
    open_view_json(&view)
}

/// 打开一条 RDP 会话，回包必带数字 `sessionId`。
///
/// 支持两种入参形态：已保存目标的 `targetId`（别名 `id`），或内联
/// `host` / `port` / `username` / 口令。口令优先级与 SSH 一致：
/// 内联 `password` > 内联 `credentialRef` > 目标自带的引用。
pub(super) async fn rdp_open(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // 工具层参数名是 targetId；GUI 端历史参数名是 id，两处取到同一个值。
    let target_id = match opt_i64(params, "targetId", MIN_TARGET_ID)? {
        Some(id) => Some(id),
        None => opt_i64(params, "id", MIN_TARGET_ID)?,
    };
    let width = opt_u16(params, "width", MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_WIDTH);
    let height = opt_u16(params, "height", MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_HEIGHT);
    // 本机账号不填域；AD 账号才需要。
    let domain = opt_str(params, "domain")?.map(str::to_owned);
    let password = opt_str(params, "password")?.map(str::to_owned);
    let credential_ref = opt_str(params, "credentialRef")?.map(str::to_owned);

    // 有 targetId 时不解析内联字段，保持旧行为：内联字段只作兜底。
    let (host, username, port) = match target_id {
        Some(_) => (None, None, None),
        None => {
            let host = opt_str(params, "host")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("缺少 `targetId`，也没有内联的 `host`"))?;
            let username = opt_str(params, "username")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("内联连接必须提供 `username`"))?;
            let port = opt_u16(params, "port", MIN_PORT, MAX_PORT)?;
            (Some(host), Some(username), port)
        }
    };
    rdp_open_typed(
        core,
        RdpOpenArgs {
            target_id,
            host,
            port,
            username,
            domain,
            width,
            height,
            password,
            credential_ref,
        },
    )
    .await
}

/// 强类型按已保存目标打开 RDP 会话；规则与 JSON 入口共用 [`rdp_open_request`]。
pub(super) async fn rdp_open_target_typed(
    core: &Core,
    target_id: i64,
) -> Result<RemoteOpenView, ToolError> {
    // 与 JSON 入口 `opt_i64(.., "targetId", MIN_TARGET_ID)` 保持同一校验与文案。
    if target_id < MIN_TARGET_ID {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    rdp_open_request(
        core,
        RdpOpenRequest {
            target: RdpTarget::Saved(target_id),
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            domain: None,
            password: None,
            credential_ref: None,
        },
    )
    .await
}

/// 打开 RDP 会话的业务实现：目标解析、口令取值、同主机收敛与建连都在这里。
async fn rdp_open_request(
    core: &Core,
    request: RdpOpenRequest,
) -> Result<RemoteOpenView, ToolError> {
    let RdpOpenRequest { target, width, height, domain, mut password, mut credential_ref } =
        request;

    // 有 targetId 时以目标簿为准，内联字段只作兜底；命中目标顺手刷新「最近使用」。
    let (host, port, username, title) = match target {
        RdpTarget::Saved(id) => {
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
        RdpTarget::Inline { host, username, port } => {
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

    // 同一主机只留一条 RDP 会话：Windows 单会话版 RDP 会把同账号的第二次连接
    // 当作「另一用户登入」，先连的那条会被服务端强行断开，前端表现为画面停在
    // 最后一帧、键鼠全部无响应。所以打开前先把同主机会话收敛成一条：
    //   · 活着且未死的 → 复用原会话号，不新建传输，也不触发互踢；
    //   · 只剩死会话或上次没走完的 Connecting 残骸 → 先关再重建。
    // 整段「查表 → 关旧 → 分配 → 建连 → 置状态」按 host:port 串行：并发两次打开
    // 同一主机时后到的请求排队，拿到守卫时看到的必然是「可复用」或「已失败」，
    // 不会两条连接同时打到同一台 Windows 上互相踢下线。
    // 判活不能只看状态字：帧泵标死后要等前端轮询快照才落到 Failed，光看状态会把
    // 一条已经死掉的会话原样交回去，前端拿到旧 id 不再建连，画面就永远停在最后一帧。
    let lock_key = format!("{}:{}", host.trim().to_ascii_lowercase(), port);
    let _open_guard = core.rdp_open_guard(&lock_key).await;

    // 旧版本或异常退出可能在同一主机留下多条会话，这里一次收齐再统一处置。
    let same_target: Vec<_> = core
        .remote
        .list()
        .into_iter()
        .filter(|info| {
            info.protocol == RemoteProtocol::Rdp
                && info.port == port
                && info.host.trim().eq_ignore_ascii_case(host.trim())
        })
        .collect();
    let (reusable, stale) = plan_reuse(same_target, |id| {
        core.remote_rdp.is_alive(id) && core.remote_rdp.matches_user(id, &username)
    });
    for info in &stale {
        let stale_id = info.id.get();
        let stale_state = info.state.as_str();
        // 先关传输再删元数据：顺序反过来，前端可能拿着已无登记的 id 去取帧。
        if let Err(error) = core.remote_rdp.close(stale_id).await {
            tracing::warn!(
                target: REMOTE_LOG_TARGET,
                session_id = stale_id,
                state = stale_state,
                %error,
                "关闭同主机残留 RDP 会话失败"
            );
        }
        core.remote.remove(info.id);
        tracing::info!(
            target: REMOTE_LOG_TARGET,
            session_id = stale_id,
            host = %host,
            port,
            state = stale_state,
            "RDP 同主机单会话：关闭失效会话 session_id={stale_id} 后重建"
        );
    }
    if let Some(info) = reusable {
        let reused_id = info.id.get();
        tracing::info!(
            target: REMOTE_LOG_TARGET,
            session_id = reused_id,
            host = %host,
            port,
            state = info.state.as_str(),
            "RDP 同主机单会话：复用 session_id={reused_id}"
        );
        return Ok(RemoteOpenView {
            session_id: reused_id,
            host,
            port,
            username,
            reused: Some(true),
        });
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
        return Err(ToolError::api(error.code(), format!("RDP 建连失败：{}", error.message())));
    }
    core.remote.set_state(session, SessionState::Ready);
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, host = %host, port, "RDP 会话已就绪");
    Ok(RemoteOpenView { session_id, host, port, username, reused: None })
}

/// 同主机会话的处置结果：可复用的那一条，与需要先关掉的残留。
type RdpReusePlan = (Option<RemoteSessionInfo>, Vec<RemoteSessionInfo>);

/// 决定同主机已有 RDP 会话里哪条可以复用、哪些要先关掉。
///
/// 抽成纯函数是因为它承载「同主机只留一条会话」的核心判定，必须能脱开网络
/// 单测三态与重复残留；`is_alive` 由调用方传注册表判活，测试里换成闭包。
/// 规则：第一条「Ready 且注册表活着」的复用；其余一律进回收名单——包括
/// Connecting（持锁期间不可能有并发建连，只能是残骸）、Failed、Closed 和
/// 已死的 Ready。
fn plan_reuse(sessions: Vec<RemoteSessionInfo>, is_alive: impl Fn(u64) -> bool) -> RdpReusePlan {
    let mut reusable = None;
    let mut stale = Vec::new();
    for info in sessions {
        let alive = matches!(info.state, SessionState::Ready) && is_alive(info.id.get());
        if alive && reusable.is_none() {
            reusable = Some(info);
        } else {
            stale.push(info);
        }
    }
    (reusable, stale)
}
/// 取最新一帧并编成 JPEG base64（强类型直调，零 JSON 参数反射）。
pub(super) async fn rdp_frame_typed(
    core: &Core,
    session_id: u64,
    quality: u8,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid("参数 `sessionId` 必须是正整数"));
    }
    let quality = quality.clamp(MIN_JPEG_QUALITY, MAX_JPEG_QUALITY);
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

/// 取最新一帧并编成 JPEG base64。
pub(super) async fn rdp_frame(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let quality =
        opt_u16(params, "quality", u16::from(MIN_JPEG_QUALITY), u16::from(MAX_JPEG_QUALITY))?
            .map(|value| u8::try_from(value).unwrap_or(DEFAULT_JPEG_QUALITY))
            .unwrap_or(DEFAULT_JPEG_QUALITY);
    rdp_frame_typed(core, session_id, quality).await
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一条会话快照；测试只关心状态与判活，其余字段给固定值。
    fn info(id: u64, state: SessionState) -> RemoteSessionInfo {
        RemoteSessionInfo {
            id: RemoteSessionId(id),
            protocol: RemoteProtocol::Rdp,
            host: "10.10.10.63".to_owned(),
            port: 3389,
            title: "u@10.10.10.63".to_owned(),
            state,
            started_at_ms: 0,
        }
    }

    /// 第一条「Ready 且活着」的复用，其余 Ready 重复/Connecting/Failed/Closed 全回收。
    #[test]
    fn plan_reuse_prefers_live_ready_session() {
        let sessions = vec![
            info(1, SessionState::Connecting),
            info(2, SessionState::Ready),
            info(3, SessionState::Ready),
            info(4, SessionState::Failed),
            info(5, SessionState::Closed),
        ];
        // 只有 2 号在注册表里活着；3 号状态是 Ready 但传输已死。
        let (reusable, stale) = plan_reuse(sessions, |id| id == 2);
        assert_eq!(reusable.map(|session| session.id.get()), Some(2));
        let stale_ids: Vec<u64> = stale.iter().map(|session| session.id.get()).collect();
        assert_eq!(stale_ids, vec![1, 3, 4, 5], "除复用项外都要先关掉重建");
    }

    /// 一条活的都没有时不能假复用，必须全部回收后再建新连接。
    #[test]
    fn plan_reuse_rebuilds_when_nothing_is_alive() {
        let sessions = vec![info(7, SessionState::Ready), info(8, SessionState::Connecting)];
        let (reusable, stale) = plan_reuse(sessions, |_| false);
        assert!(reusable.is_none());
        assert_eq!(stale.len(), 2);
    }

    /// 空表代表首次连接，什么都不用关。
    #[test]
    fn plan_reuse_empty_means_fresh_connect() {
        let (reusable, stale) = plan_reuse(Vec::new(), |_| true);
        assert!(reusable.is_none());
        assert!(stale.is_empty());
    }

    /// 守卫粒度是 host:port：同键串行，不同键互不阻塞。
    #[tokio::test]
    async fn rdp_open_guard_serializes_same_host_only() {
        let core = std::sync::Arc::new(Core::new_for_test().await);
        let guard = core.rdp_open_guard("10.10.10.63:3389").await;

        let waiter = {
            let core = std::sync::Arc::clone(&core);
            tokio::spawn(async move {
                let _guard = core.rdp_open_guard("10.10.10.63:3389").await;
            })
        };
        // 后到的同键请求必须卡在守卫上。
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "同键第二个请求不应越过守卫");

        // 不同键立即可拿，证明锁的粒度不是全局。
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            core.rdp_open_guard("10.10.10.64:3389"),
        )
        .await
        .expect("不同主机的守卫不应被阻塞");

        drop(guard);
        drop(other);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("释放守卫后同键请求必须完成")
            .expect("等待任务不应 panic");
    }
}
