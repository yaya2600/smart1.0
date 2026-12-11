//! RDP 光标推送命令：经 Tauri 2 二进制 `Channel` 实时下发远端光标（零轮询、零 Base64）。
//!
//! 帧线格式（14 字节小端定长头 + 可选原始 RGBA 像素）：
//! - `[0]`：kind（0=default, 1=hidden, 2=position, 3=bitmap）
//! - `[1]`：保留字节（0）
//! - `[2..4]`：x（u16 LE）
//! - `[4..6]`：y（u16 LE）
//! - `[6..8]`：width（u16 LE，仅 bitmap 非 0）
//! - `[8..10]`：height（u16 LE，仅 bitmap 非 0）
//! - `[10..12]`：hotspot_x（u16 LE，仅 bitmap 有效）
//! - `[12..14]`：hotspot_y（u16 LE，仅 bitmap 有效）
//! - `[14..]`：行优先原始 RGBA 像素字节（仅 bitmap 非空）

use std::sync::Arc;

use smartlink_app::Core;
use smartlink_core::remote::rdp::{RdpPointer, RdpPointerKind};
use smartlink_core::remote::rdp_registry::RdpStreamKind;
use smartlink_core::remote::{RemoteProtocol, RemoteSessionId};
use tauri::State;

/// 二进制光标帧头长度（字节）：kind(1) + pad(1) + 6 个 u16(12)。
const POINTER_HEADER_BYTES: usize = 14;
/// 光标类型线编码：恢复默认系统光标。
const KIND_DEFAULT: u8 = 0;
/// 光标类型线编码：隐藏系统光标。
const KIND_HIDDEN: u8 = 1;
/// 光标类型线编码：服务端指定坐标。
const KIND_POSITION: u8 = 2;
/// 光标类型线编码：自定义 RGBA 位图光标。
const KIND_BITMAP: u8 = 3;

/// 将 `RdpPointer` 编码为紧凑小端二进制帧（零 Base64）。
fn encode_pointer_wire(pointer: &RdpPointer) -> Option<Vec<u8>> {
    let (kind_byte, width, height, hotspot_x, hotspot_y, rgba): (u8, u16, u16, u16, u16, &[u8]) =
        match pointer.kind {
            RdpPointerKind::Default => (KIND_DEFAULT, 0, 0, 0, 0, &[]),
            RdpPointerKind::Hidden => (KIND_HIDDEN, 0, 0, 0, 0, &[]),
            RdpPointerKind::Position => (KIND_POSITION, 0, 0, 0, 0, &[]),
            RdpPointerKind::Bitmap => {
                let cursor = pointer.cursor.as_ref()?;
                (
                    KIND_BITMAP,
                    cursor.width,
                    cursor.height,
                    cursor.hotspot_x,
                    cursor.hotspot_y,
                    cursor.rgba.as_slice(),
                )
            }
        };

    let mut wire = Vec::with_capacity(POINTER_HEADER_BYTES + rgba.len());
    wire.push(kind_byte);
    wire.push(0);
    wire.extend_from_slice(&pointer.x.to_le_bytes());
    wire.extend_from_slice(&pointer.y.to_le_bytes());
    wire.extend_from_slice(&width.to_le_bytes());
    wire.extend_from_slice(&height.to_le_bytes());
    wire.extend_from_slice(&hotspot_x.to_le_bytes());
    wire.extend_from_slice(&hotspot_y.to_le_bytes());
    wire.extend_from_slice(rgba);
    Some(wire)
}

/// 订阅 RDP 远端光标实时二进制推送（Tauri 2 `Channel` 原始字节流）。
#[tauri::command]
pub async fn remote_rdp_pointer_attach(
    state: State<'_, Arc<Core>>,
    session_id: u64,
    on_pointer: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    let info = state
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| format!("NOT_FOUND: 远程会话 {session_id} 不存在"))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err("INVALID_ARGS: 该会话不是 RDP，光标推送通道只服务图形桌面".to_owned());
    }

    let Some(mut cancel) = state.remote_rdp.begin_stream_attach(session_id, RdpStreamKind::Pointer)
    else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的光标通道不可用"));
    };
    let Some(mut rx) = state.remote_rdp.subscribe_pointer(session_id) else {
        return Err(format!("NOT_FOUND: RDP 会话 {session_id} 的光标通道不可用"));
    };

    tauri::async_runtime::spawn(async move {
        // 先补发当前已有光标，确保切换回页签时立即恢复远端当前形状。
        let initial = rx.borrow_and_update().clone();
        if let Some(pointer) = initial
            && let Some(wire) = encode_pointer_wire(&pointer)
            && on_pointer.send(tauri::ipc::InvokeResponseBody::Raw(wire)).is_err()
        {
            return;
        }

        loop {
            tokio::select! {
                biased;
                _ = cancel.changed() => break,
                changed = rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let next = rx.borrow_and_update().clone();
                    if let Some(pointer) = next
                        && let Some(wire) = encode_pointer_wire(&pointer)
                        && on_pointer.send(tauri::ipc::InvokeResponseBody::Raw(wire)).is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use smartlink_core::remote::rdp::RdpCursorBitmap;

    use super::*;

    #[test]
    fn encode_pointer_wire_packs_header_and_raw_rgba() {
        let pointer = RdpPointer::bitmap(Arc::new(RdpCursorBitmap {
            width: 2,
            height: 1,
            hotspot_x: 1,
            hotspot_y: 0,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        }));
        let wire = encode_pointer_wire(&pointer).expect("应编码成功");
        assert_eq!(wire.len(), POINTER_HEADER_BYTES + 8);
        assert_eq!(wire[0], KIND_BITMAP);
        assert_eq!(u16::from_le_bytes([wire[6], wire[7]]), 2);
        assert_eq!(u16::from_le_bytes([wire[8], wire[9]]), 1);
        assert_eq!(u16::from_le_bytes([wire[10], wire[11]]), 1);
        assert_eq!(u16::from_le_bytes([wire[12], wire[13]]), 0);
        assert_eq!(&wire[POINTER_HEADER_BYTES..], &[255, 0, 0, 255, 0, 255, 0, 255]);
    }
}
