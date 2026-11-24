//! 远端指针状态的轻量快照。
//!
//! 为什么不直接把 `Arc<DecodedPointer>` 送到前端：指针位图是 ironrdp 的内部类型，
//! 既没有序列化实现，跨 Tauri IPC 也没法直接搬；前端真正需要的是「现在要不要隐藏
//! 系统光标」和「服务端指定了哪个位置」。所以会话层只提炼这三个状态，
//! 位图渲染留给后续单独一轮（需要自定义光标绘制）。

/// 远端指针当前形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpPointerKind {
    /// 服务端要求恢复成默认系统光标（服务器端绘制，客户端不画）。
    Default,
    /// 服务端要求隐藏光标（例如进入全屏播放或游戏内自绘准星）。
    Hidden,
    /// 服务端报告了新的指针坐标（像素，相对远端桌面左上角）。
    Position,
}

/// 一次指针状态更新。
///
/// 单用户本机工具只需要「最新状态」，不需要历史序列；坐标对非 `Position`
/// 形态无意义，两个字段固定写 0，避免下游误读陈旧坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RdpPointer {
    /// 当前形态。
    pub kind: RdpPointerKind,
    /// 指针水平坐标（远端像素）；仅 `kind == Position` 时有效。
    pub x: u16,
    /// 指针垂直坐标（远端像素）；仅 `kind == Position` 时有效。
    pub y: u16,
}

impl RdpPointer {
    /// 构造「恢复默认光标」状态。
    pub fn default_cursor() -> Self {
        Self { kind: RdpPointerKind::Default, x: 0, y: 0 }
    }

    /// 构造「隐藏光标」状态。
    pub fn hidden() -> Self {
        Self { kind: RdpPointerKind::Hidden, x: 0, y: 0 }
    }

    /// 构造「指针移动」状态。
    pub fn position(x: u16, y: u16) -> Self {
        Self { kind: RdpPointerKind::Position, x, y }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_position_states_zero_coordinates() {
        let default = RdpPointer::default_cursor();
        assert_eq!(default.kind, RdpPointerKind::Default);
        assert_eq!((default.x, default.y), (0, 0));

        let hidden = RdpPointer::hidden();
        assert_eq!(hidden.kind, RdpPointerKind::Hidden);
        assert_eq!((hidden.x, hidden.y), (0, 0));
    }

    #[test]
    fn position_keeps_coordinates() {
        let pointer = RdpPointer::position(1280, 720);
        assert_eq!(pointer.kind, RdpPointerKind::Position);
        assert_eq!(pointer.x, 1280);
        assert_eq!(pointer.y, 720);
    }
}
