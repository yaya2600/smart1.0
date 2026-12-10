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

/// 帧推送消息类型：前端协议第一个字节，用来区分帧与光标。
pub const MSG_TYPE_FRAME: u8 = 1;

/// 单块矩形更新的像素编码格式；取值同时是前端协议里的 `format` 字节。
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RectFormat {
    /// 0：紧密排列的 RGBA8888，长度 = `w * h * 4`。RDP 位图只会产生这一种。
    Rgba = 0,
    /// 1：JPEG 整块，前端用 `createImageBitmap` 解码。留给后续编码器，本期不产生。
    Jpeg = 1,
    /// 2：复制矩形，`payload` 只有 4 字节源坐标（`src_x`、`src_y` 各 u16）。
    CopyRect = 2,
    /// 3：H.264 帧，本期不产生，占位让前端协议先认。
    H264 = 3,
}

/// 一块脏区包围盒（左上角 + 宽高，单位像素）。
///
/// 前端用它决定 WebGL 纹理更新范围和整屏重绘兜底；审计时也能直接看出
/// 一次更新到底覆盖了多少面积，比只给矩形清单好排查。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyArea {
    /// 左上角横坐标。
    pub x: u16,
    /// 左上角纵坐标。
    pub y: u16,
    /// 宽度；`0` 表示没有脏区。
    pub w: u16,
    /// 高度；`0` 表示没有脏区。
    pub h: u16,
}

impl DirtyArea {
    /// 空脏区：宽或高为 0 都视为空，前端据此跳过绘制。
    pub const EMPTY: Self = Self { x: 0, y: 0, w: 0, h: 0 };

    /// 宽或高为 0 即没有像素需要重画。
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// 覆盖整块桌面时的脏区。
    pub fn full(width: u16, height: u16) -> Self {
        Self { x: 0, y: 0, w: width, h: height }
    }
}

/// 一块矩形更新的负载。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RectPayload {
    /// 矩形左上角横坐标（含）。
    pub x: u16,
    /// 矩形左上角纵坐标（含）。
    pub y: u16,
    /// 矩形宽度（像素，闭区间）。
    pub w: u16,
    /// 矩形高度（像素，闭区间）。
    pub h: u16,
    /// 像素编码格式。
    pub format: RectFormat,
    /// 按 `format` 解释的字节；RGBA 时长度 = `w * h * 4`。
    pub payload: Vec<u8>,
}

impl RectPayload {
    /// 前端协议里单块矩形的固定头长度：
    /// `u16 x + u16 y + u16 w + u16 h + u8 format + u8 保留 + u32 长度`。
    pub const HEADER_LEN: usize = 14;
}

/// 一次帧更新。
///
/// 与会话共享：`sequence` 单调递增，`rects` 只含本次真正变化的区域；
/// 注册表据此合成整屏给 AI，前端据此只上传变化区域给 WebGL 纹理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameUpdate {
    /// 远端桌面宽度（像素）。
    pub width: u16,
    /// 远端桌面高度（像素）。
    pub height: u16,
    /// 与 `RdpFrame` 同一套序号，从 1 起单调递增。
    pub sequence: u64,
    /// 本次更新的脏区包围盒；`rects` 为空时前端应只用它做局部清屏。
    pub damage: DirtyArea,
    /// 本次要应用的矩形，按服务端产出的顺序排列。
    pub rects: Vec<RectPayload>,
}

impl FrameUpdate {
    /// 前端协议里帧消息的固定头长度：
    /// `u8 消息类型 + u8 保留 + u16 矩形数 + u16 宽 + u16 高 + u64 序号
    ///  + u16 dx + u16 dy + u16 dw + u16 dh`。
    ///
    /// 宽高单独放头部而不是从矩形推：前端建纹理、分辨率变化判定都靠它；
    /// 序号用于丢弃乱序或重复的帧。
    pub const HEADER_LEN: usize = 24;

    /// 是否只有一条覆盖整屏的 RGBA 矩形。
    ///
    /// 注册表在订阅者落后、尺寸刚变化时会推整屏 keyframe；前端拿这条判断
    /// 要不要直接把纹理整块替换，省掉逐块 `texSubImage2D` 的开销。
    pub fn is_full_frame(&self) -> bool {
        self.damage == DirtyArea::full(self.width, self.height)
            && self.rects.len() == 1
            && self.rects[0].x == 0
            && self.rects[0].y == 0
            && self.rects[0].w == self.width
            && self.rects[0].h == self.height
    }

    /// 序列化后的总字节数；用于一次性预留缓冲，避免拼包时反复扩容。
    pub fn wire_len(&self) -> usize {
        let count = usize::from(u16::try_from(self.rects.len()).unwrap_or(u16::MAX));
        Self::HEADER_LEN
            + self
                .rects
                .iter()
                .take(count)
                .map(|rect| RectPayload::HEADER_LEN + rect.payload.len())
                .sum::<usize>()
    }

    /// 按前端协议序列化到 `out`（小端）。
    ///
    /// 放在 core 里而不是 master 命令里：字节布局只有一份，单测能直接钉死长度，
    /// 前端 `frameProtocol.ts` 按同样的顺序解析。
    pub fn to_wire(&self, out: &mut Vec<u8>) {
        let rect_count = u16::try_from(self.rects.len()).unwrap_or(u16::MAX);
        out.reserve(self.wire_len());
        out.push(MSG_TYPE_FRAME);
        out.push(0);
        out.extend_from_slice(&rect_count.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.sequence.to_le_bytes());
        out.extend_from_slice(&self.damage.x.to_le_bytes());
        out.extend_from_slice(&self.damage.y.to_le_bytes());
        out.extend_from_slice(&self.damage.w.to_le_bytes());
        out.extend_from_slice(&self.damage.h.to_le_bytes());
        for rect in self.rects.iter().take(usize::from(rect_count)) {
            out.extend_from_slice(&rect.x.to_le_bytes());
            out.extend_from_slice(&rect.y.to_le_bytes());
            out.extend_from_slice(&rect.w.to_le_bytes());
            out.extend_from_slice(&rect.h.to_le_bytes());
            out.push(rect.format as u8);
            out.push(0);
            let len = u32::try_from(rect.payload.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&rect.payload);
        }
    }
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
    #[test]
    fn frame_update_wire_layout_is_stable() {
        let update = FrameUpdate {
            width: 2,
            height: 2,
            sequence: 7,
            damage: DirtyArea { x: 0, y: 0, w: 2, h: 2 },
            rects: vec![RectPayload {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
                format: RectFormat::Rgba,
                payload: vec![9u8; 16],
            }],
        };
        let mut wire = Vec::new();
        update.to_wire(&mut wire);
        // 头 24 + 矩形头 14 + 像素 16。
        assert_eq!(wire.len(), FrameUpdate::HEADER_LEN + RectPayload::HEADER_LEN + 16);
        assert_eq!(wire[0], MSG_TYPE_FRAME);
        assert_eq!(u16::from_le_bytes([wire[2], wire[3]]), 1);
        assert_eq!(u16::from_le_bytes([wire[4], wire[5]]), 2);
        assert_eq!(u16::from_le_bytes([wire[6], wire[7]]), 2);
        assert_eq!(
            u64::from_le_bytes([
                wire[8], wire[9], wire[10], wire[11], wire[12], wire[13], wire[14], wire[15]
            ]),
            7
        );
        // 脏区包围盒在 16..24：dx 0 / dy 0 / dw 2 / dh 2。
        assert_eq!(u16::from_le_bytes([wire[20], wire[21]]), 2);
        // 矩形头从 24 起：x 0 / y 0 / w 2 / h 2 / format 0 / 保留 0 / 长度 16。
        assert_eq!(u16::from_le_bytes([wire[24], wire[25]]), 0);
        assert_eq!(wire[32], 0);
        assert_eq!(u32::from_le_bytes([wire[34], wire[35], wire[36], wire[37]]), 16);
        assert!(update.is_full_frame());
    }

    #[test]
    fn partial_rect_is_not_full_frame() {
        let update = FrameUpdate {
            width: 100,
            height: 50,
            sequence: 3,
            damage: DirtyArea { x: 4, y: 8, w: 10, h: 10 },
            rects: vec![RectPayload {
                x: 4,
                y: 8,
                w: 10,
                h: 10,
                format: RectFormat::Rgba,
                payload: vec![0u8; 400],
            }],
        };
        assert!(!update.is_full_frame());
        assert!(DirtyArea::EMPTY.is_empty());
    }

    #[test]
    fn to_wire_matches_wire_len_and_preallocates_pixels() {
        let update = FrameUpdate {
            width: 8,
            height: 8,
            sequence: 11,
            damage: DirtyArea { x: 0, y: 0, w: 4, h: 4 },
            rects: vec![RectPayload {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
                format: RectFormat::Rgba,
                payload: vec![42u8; 64],
            }],
        };
        let mut wire = Vec::new();
        update.to_wire(&mut wire);
        assert_eq!(wire.len(), update.wire_len());
        assert!(wire.capacity() >= update.wire_len());
    }
}
