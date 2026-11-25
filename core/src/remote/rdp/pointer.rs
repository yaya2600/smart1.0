//! 远端指针状态的轻量快照。
//!
//! 为什么不直接把 `Arc<DecodedPointer>` 送到前端：它是 ironrdp 的内部类型，既没有
//! 序列化实现，跨 Tauri IPC 也没法直接搬。这里把指针拆成两种信息：
//! - 形态（默认 / 隐藏 / 位置 / 位图），决定前端要不要自绘光标、要不要隐藏系统光标；
//! - 位图本体（RGBA 字节 + 热点），只在形状变化时下发一次，前端缓存成 CSS cursor。
//!
//! 坐标语义：`x` / `y` 只在 `Position` 形态有效，其余形态固定写 0，避免下游误读陈旧坐标。

use std::sync::Arc;

/// FNV-1a 64 位偏移基址（算法标准常量，来自 Landon Noll 的 FNV 规范）。
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64 位质数（同一规范）。
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// 远端光标位图。
///
/// 会话层已经从 ironrdp 的 `DecodedPointer` 拷出字节，命令层与前端只认这个结构。
/// 采用 `Arc` 共享：同一张位图可能被多次轮询读到，避免每轮复制几十 KB。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpCursorBitmap {
    /// 位图宽度（像素）。
    pub width: u16,
    /// 位图高度（像素）。
    pub height: u16,
    /// 热点水平坐标（像素，相对位图左上角）；点击落点对齐用。
    pub hotspot_x: u16,
    /// 热点垂直坐标（像素，相对位图左上角）。
    pub hotspot_y: u16,
    /// 行优先 RGBA 像素，长度恒为 `width * height * 4`。
    ///
    /// 当前协商使用 ironrdp 的 Accelerated 目标（非预乘 alpha），可直接喂浏览器
    /// `ImageData`；若将来改成 Software 目标，必须在这里做反预乘，否则半透明边缘发黑。
    pub rgba: Vec<u8>,
}

impl RdpCursorBitmap {
    /// 校验字节长度后构造位图；长度不符返回 `None`。
    ///
    /// 上游解码器理论上不会给出错长数据，但这里是唯一跨模块边界，宁可丢掉一张
    /// 光标也不要把越界数据塞进前端。
    pub fn new(
        width: u16,
        height: u16,
        hotspot_x: u16,
        hotspot_y: u16,
        rgba: Vec<u8>,
    ) -> Option<Self> {
        let expected = usize::from(width) * usize::from(height) * 4;
        if rgba.len() != expected {
            return None;
        }
        Some(Self { width, height, hotspot_x, hotspot_y, rgba })
    }

    /// 位图内容指纹（FNV-1a 64）。
    ///
    /// 用途只有一个：会话层判断服务端是否重复下发同一张光标。撞哈希的后果是
    /// 漏发一次形状更新，不涉及数据正确性，因此不引入更重的校验和。
    pub fn fingerprint(&self) -> u64 {
        let mut hash = FNV_OFFSET_BASIS;
        fnv1a_update(&mut hash, &self.width.to_le_bytes());
        fnv1a_update(&mut hash, &self.height.to_le_bytes());
        fnv1a_update(&mut hash, &self.hotspot_x.to_le_bytes());
        fnv1a_update(&mut hash, &self.hotspot_y.to_le_bytes());
        fnv1a_update(&mut hash, &self.rgba);
        hash
    }
}

/// FNV-1a 单步累积；拆成函数避免 `fingerprint` 里重复五行。
fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// 远端指针当前形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpPointerKind {
    /// 服务端要求恢复成默认系统光标（服务器端绘制，客户端不画）。
    Default,
    /// 服务端要求隐藏光标（例如进入全屏播放或游戏内自绘准星）。
    Hidden,
    /// 服务端报告了新的指针坐标（像素，相对远端桌面左上角）。
    Position,
    /// 服务端下发了光标位图，客户端要自绘成 CSS cursor。
    Bitmap,
}

/// 一次指针状态更新。
///
/// 单用户本机工具只需要「最新状态」，不需要历史序列；坐标对非 `Position`
/// 形态无意义，固定写 0。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpPointer {
    /// 当前形态。
    pub kind: RdpPointerKind,
    /// 指针水平坐标（远端像素）；仅 `kind == Position` 时有效。
    pub x: u16,
    /// 指针垂直坐标（远端像素）；仅 `kind == Position` 时有效。
    pub y: u16,
    /// 光标位图；仅 `kind == Bitmap` 时有值。
    pub cursor: Option<Arc<RdpCursorBitmap>>,
}

impl RdpPointer {
    /// 构造「恢复默认光标」状态。
    pub fn default_cursor() -> Self {
        Self { kind: RdpPointerKind::Default, x: 0, y: 0, cursor: None }
    }

    /// 构造「隐藏光标」状态。
    pub fn hidden() -> Self {
        Self { kind: RdpPointerKind::Hidden, x: 0, y: 0, cursor: None }
    }

    /// 构造「指针移动」状态。
    pub fn position(x: u16, y: u16) -> Self {
        Self { kind: RdpPointerKind::Position, x, y, cursor: None }
    }

    /// 构造「下发位图」状态。
    pub fn bitmap(cursor: Arc<RdpCursorBitmap>) -> Self {
        Self { kind: RdpPointerKind::Bitmap, x: 0, y: 0, cursor: Some(cursor) }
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

    #[test]
    fn bitmap_requires_full_rgba_len() {
        // 2x2 需要 16 字节；少一个字节就必须拒绝，否则前端会读到错位像素。
        assert!(RdpCursorBitmap::new(2, 2, 0, 0, vec![0; 15]).is_none());
        let cursor = RdpCursorBitmap::new(2, 2, 1, 1, vec![0; 16]).expect("长度正确应通过");
        let pointer = RdpPointer::bitmap(Arc::new(cursor));
        assert_eq!(pointer.kind, RdpPointerKind::Bitmap);
        assert!(pointer.cursor.is_some());
    }

    #[test]
    fn fingerprint_changes_with_pixels() {
        let base = RdpCursorBitmap::new(1, 1, 0, 0, vec![0, 0, 0, 255]).expect("构造");
        let changed = RdpCursorBitmap::new(1, 1, 0, 0, vec![255, 0, 0, 255]).expect("构造");
        assert_ne!(base.fingerprint(), changed.fingerprint());
        // 热点变化也应改变指纹：同一像素、不同热点是两张不同的光标。
        let moved = RdpCursorBitmap::new(1, 1, 1, 0, vec![0, 0, 0, 255]).expect("构造");
        assert_ne!(base.fingerprint(), moved.fingerprint());
    }

    #[test]
    fn non_bitmap_states_have_no_cursor() {
        assert!(RdpPointer::default_cursor().cursor.is_none());
        assert!(RdpPointer::hidden().cursor.is_none());
        assert!(RdpPointer::position(1, 2).cursor.is_none());
    }
}
