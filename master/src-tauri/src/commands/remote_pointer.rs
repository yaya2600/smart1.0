//! RDP 光标状态命令：把 core 的指针快照翻成前端可直接渲染的结构。
//!
//! 位图光标只在形状变化时下发一次；命令层不缓存、不做去重（去重在会话层按
//! 指纹完成），这里只负责 base64 编码——前端用 `atob` 还原成 RGBA 写进离屏
//! 画布，再转成 CSS `cursor: url(...)`。

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use smartlink_app::Core;
use smartlink_core::remote::rdp::RdpPointerKind;
use smartlink_core::remote::{RemoteProtocol, RemoteSessionId};
use tauri::State;

/// 前端看到的一次远端光标状态。
///
/// `kind` 决定前端怎么处理：
/// - `default`：恢复系统光标；
/// - `hidden`：隐藏系统光标（`cursor: none`）；
/// - `position`：只更新坐标（当前不单独绘制，留给将来画布内光标）；
/// - `bitmap`：用 `rgbaBase64` + 热点自绘成 CSS cursor。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointerView {
    /// 光标形态：`default` / `hidden` / `position` / `bitmap`。
    pub kind: String,
    /// 指针水平坐标（远端像素）；仅 `position` 有意义。
    pub x: u16,
    /// 指针垂直坐标（远端像素）；仅 `position` 有意义。
    pub y: u16,
    /// 位图宽度（像素）；仅 `bitmap` 有值。
    pub width: Option<u16>,
    /// 位图高度（像素）；仅 `bitmap` 有值。
    pub height: Option<u16>,
    /// 热点水平坐标（像素）；仅 `bitmap` 有值。
    pub hotspot_x: Option<u16>,
    /// 热点垂直坐标（像素）；仅 `bitmap` 有值。
    pub hotspot_y: Option<u16>,
    /// 行优先 RGBA 原始字节的 base64；仅 `bitmap` 有值。
    pub rgba_base64: Option<String>,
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
        return Err("INVALID_ARGS: 该会话不是 RDP，光标状态只服务图形桌面".to_owned());
    }

    let Some(pointer) = state.remote_rdp.pointer(session_id) else {
        return Ok(None);
    };

    let mut view = PointerView {
        kind: String::new(),
        x: pointer.x,
        y: pointer.y,
        width: None,
        height: None,
        hotspot_x: None,
        hotspot_y: None,
        rgba_base64: None,
    };
    view.kind = match pointer.kind {
        RdpPointerKind::Default => "default",
        RdpPointerKind::Hidden => "hidden",
        RdpPointerKind::Position => "position",
        RdpPointerKind::Bitmap => "bitmap",
    }
    .to_owned();
    if pointer.kind == RdpPointerKind::Bitmap {
        let Some(cursor) = pointer.cursor else {
            // 会话层保证 Bitmap 一定带位图；到这里说明上游状态不一致，按错误上报。
            return Err("PROTOCOL_ERROR: 位图光标缺少位图数据".to_owned());
        };
        view.width = Some(cursor.width);
        view.height = Some(cursor.height);
        view.hotspot_x = Some(cursor.hotspot_x);
        view.hotspot_y = Some(cursor.hotspot_y);
        view.rgba_base64 = Some(BASE64.encode(&cursor.rgba));
    }
    Ok(Some(view))
}
