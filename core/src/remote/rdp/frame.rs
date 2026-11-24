//! 桌面尺寸夹取与 RGBA 帧快照。
//!
//! 前端按 `ImageData` 直接画：`rgba` 是 R,G,B,A 顺序的 8888 像素，
//! 长度严格等于 `width * height * 4`，不做行尾填充（DecodedImage 的 stride 已按紧密排列处理）。

/// 远端桌面最小边（像素）。低于这个值 RDP 服务端会拒绝或直接黑屏。
pub const MIN_DESKTOP_EDGE: u16 = 200;
/// 远端桌面最大边（像素）。单用户本机工具，超过 8K 宽已经超出任何显示器。
pub const MAX_DESKTOP_EDGE: u16 = 8192;
/// 偶数对齐掩码：RDP 位图宽度按 2 像素对齐最稳，清掉最低位即可。
const EVEN_ALIGN_MASK: u16 = !1;
/// 每个像素的字节数（RGBA8888）。
pub const BYTES_PER_PIXEL: usize = 4;

/// 把调用方给的期望尺寸夹到 `200..=8192` 并做偶数对齐。
///
/// 为什么夹取：服务端对极小/极大桌面会直接拒绝激活，
/// 提前归一化能让 `connect` 与 `resize` 用同一套边界。
pub fn clamp_desktop_size(width: u16, height: u16) -> (u16, u16) {
    (clamp_edge(width), clamp_edge(height))
}

/// 单边夹取：先夹范围再清最低位。
fn clamp_edge(edge: u16) -> u16 {
    edge.clamp(MIN_DESKTOP_EDGE, MAX_DESKTOP_EDGE) & EVEN_ALIGN_MASK
}

/// 下一帧序号：从 1 起单调递增，饱和到 `u64::MAX` 而不是回绕。
pub fn next_sequence(current: u64) -> u64 {
    current.saturating_add(1)
}

/// 一帧远端桌面快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpFrame {
    /// 桌面宽度（像素），与产生该帧时的会话尺寸一致。
    pub width: u16,
    /// 桌面高度（像素），与产生该帧时的会话尺寸一致。
    pub height: u16,
    /// RGBA8888，长度 = `width * height * BYTES_PER_PIXEL`。
    pub rgba: Vec<u8>,
    /// 单调递增帧序号，从 1 起。
    pub sequence: u64,
}

impl RdpFrame {
    /// 由一块 RGBA 缓冲组帧；长度不符时返回 `None`，由调用方转成协议错误。
    ///
    /// 不做拷贝与换序：`DecodedImage` 的 `PixelFormat::RgbA32` 在内存里就是 RGBA 顺序。
    pub fn new(width: u16, height: u16, rgba: Vec<u8>, sequence: u64) -> Option<Self> {
        let expected = expected_rgba_len(width, height);
        if rgba.len() == expected { Some(Self { width, height, rgba, sequence }) } else { None }
    }
}

/// RGBA 缓冲应有的字节数；用 `usize` 计算，避免 u16 相乘溢出。
pub fn expected_rgba_len(width: u16, height: u16) -> usize {
    usize::from(width) * usize::from(height) * BYTES_PER_PIXEL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_handles_zero_and_oversize() {
        assert_eq!(clamp_desktop_size(0, u16::MAX), (MIN_DESKTOP_EDGE, MAX_DESKTOP_EDGE));
        assert_eq!(clamp_desktop_size(1921, 1081), (1920, 1080));
        assert_eq!(clamp_desktop_size(201, 203), (200, 202));
    }

    #[test]
    fn frame_requires_matching_rgba_length() {
        let bytes = expected_rgba_len(2, 2);
        assert_eq!(bytes, 16);
        let frame = RdpFrame::new(2, 2, vec![0u8; bytes], 1).expect("长度正确应组帧成功");
        assert_eq!(frame.rgba.len(), 16);
        assert_eq!(frame.sequence, 1);
        assert!(RdpFrame::new(2, 2, vec![0u8; bytes - 1], 1).is_none());
    }

    #[test]
    fn sequence_starts_at_one_and_increases() {
        let first = next_sequence(0);
        let second = next_sequence(first);
        assert_eq!(first, 1);
        assert_eq!(second, 2);
        assert!(second > first);
        // 饱和而不是回绕：越界输入不应变回 0。
        assert_eq!(next_sequence(u64::MAX), u64::MAX);
    }
}
