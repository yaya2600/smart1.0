//! RGBA 帧快照转 JPEG。
//!
//! 放在 core 而不是命令层：master 不依赖 `image` crate，而 RDP 取帧与读屏
//! 必须共用同一条 `image_encode` 路径，否则两处的缩放/质量参数会各改各的、
//! 最终同一块桌面在两个功能里画出来不一样。
//!
//! 纯 CPU、无 IO：调用方应放进阻塞线程池，避免一帧 720p 的编码卡住 IPC 运行时。

use crate::rdp::frame::{BYTES_PER_PIXEL, RdpFrame};
use smartlink_image::image_encode;

/// 把一帧 RGBA 快照编成 JPEG 字节，写进调用方给的缓冲。
///
/// `out` 被复用：内层先 `clear()` 再写，容量留给下一帧。GUI 每 66 ms 轮询一次，
/// 这里省掉的是每帧一次 0→数百 KB 的扩容与搬移。
///
/// 返回的 `String` 已带稳定错误码前缀（`INVALID_FRAME` / `IMAGE_ENCODE_FAILED`），
/// 命令层可以直接透传给前端。
pub fn encode_frame_jpeg_into(
    frame: &RdpFrame,
    quality: u8,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let pixel_count = usize::from(frame.width) * usize::from(frame.height);
    let expected = pixel_count * BYTES_PER_PIXEL;
    if frame.rgba.len() != expected {
        return Err(format!(
            "INVALID_FRAME: RGBA 缓冲长度 {} 与 {}x{} 不符（应为 {}）",
            frame.rgba.len(),
            frame.width,
            frame.height,
            expected
        ));
    }

    // 直接把 RGBA 交给 JPEG 编码器：JPEG 没有 alpha 通道，编码器收到 Rgba8
    // 输入时逐像素 `to_rgb()` 丢掉 alpha，输出与旧的「先转 RGB 再编码」逐字节
    // 一致；区别是不再需要每帧一整块 RGB 暂存（1080p 约 6 MB）。
    image_encode::encode_jpeg_rgba_into(
        &frame.rgba,
        u32::from(frame.width),
        u32::from(frame.height),
        quality,
        out,
    )
    .map_err(|error| error.to_string())
}

/// 把一帧 RGBA 快照编成 JPEG 字节（每次新分配输出缓冲）。
///
/// 保留这个签名给一次性调用方；高频取帧路径用 [`encode_frame_jpeg_into`]
/// 复用缓冲，避免每帧重新扩容。
pub fn encode_frame_jpeg(frame: &RdpFrame, quality: u8) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    encode_frame_jpeg_into(frame, quality, &mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartlink_image::image_encode::DEFAULT_JPEG_QUALITY;

    #[test]
    fn encode_frame_jpeg_produces_jpeg_magic() {
        let frame = RdpFrame::new(2, 2, vec![200u8; 2 * 2 * BYTES_PER_PIXEL], 1)
            .expect("长度正确应组帧成功");
        let bytes = encode_frame_jpeg(&frame, DEFAULT_JPEG_QUALITY).expect("应编码成功");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG 必须以 FFD8 开头");
    }

    #[test]
    fn encode_frame_jpeg_rejects_short_buffer() {
        let frame = RdpFrame { width: 2, height: 2, rgba: vec![0u8; 3], sequence: 1 };
        let error = encode_frame_jpeg(&frame, DEFAULT_JPEG_QUALITY).expect_err("长度不符应报错");
        assert!(error.starts_with("INVALID_FRAME:"), "错误应带稳定码前缀：{error}");
    }

    /// 复用同一输出缓冲连编两次：结果必须与每次新分配的旧路径逐字节一致。
    #[test]
    fn encode_frame_jpeg_into_reuses_buffer() {
        let frame = RdpFrame::new(4, 3, (0..4 * 3 * BYTES_PER_PIXEL).map(|v| v as u8).collect(), 1)
            .expect("长度正确应组帧成功");
        let mut out = Vec::new();
        encode_frame_jpeg_into(&frame, DEFAULT_JPEG_QUALITY, &mut out).expect("应编码成功");
        let first = out.clone();
        encode_frame_jpeg_into(&frame, DEFAULT_JPEG_QUALITY, &mut out).expect("应编码成功");
        assert_eq!(out, first, "复用缓冲不得残留上一帧字节");
        assert_eq!(out, encode_frame_jpeg(&frame, DEFAULT_JPEG_QUALITY).expect("应编码成功"));
    }

    /// 长度不符时必须在清空缓冲之前失败，调用方复用槽位不会被破坏。
    #[test]
    fn encode_frame_jpeg_into_keeps_buffer_on_invalid_frame() {
        let frame = RdpFrame { width: 2, height: 2, rgba: vec![0u8; 3], sequence: 1 };
        let mut out = b"keep".to_vec();
        let error = encode_frame_jpeg_into(&frame, DEFAULT_JPEG_QUALITY, &mut out)
            .expect_err("长度不符应报错");
        assert!(error.starts_with("INVALID_FRAME:"), "错误应带稳定码前缀：{error}");
        assert_eq!(out, b"keep", "校验失败不得清空或改写输出缓冲");
    }
}
