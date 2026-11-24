//! RGBA 帧快照转 JPEG。
//!
//! 放在 core 而不是命令层：master 不依赖 `image` crate，而 RDP 取帧与读屏
//! 必须共用同一条 `image_encode` 路径，否则两处的缩放/质量参数会各改各的、
//! 最终同一块桌面在两个功能里画出来不一样。
//!
//! 纯 CPU、无 IO：调用方应放进阻塞线程池，避免一帧 720p 的编码卡住 IPC 运行时。

use image::RgbImage;

use crate::image_encode;
use crate::remote::rdp::frame::{BYTES_PER_PIXEL, RdpFrame};

/// RGB 三通道数：JPEG 编码器只吃 R、G、B，alpha 在这里被丢弃。
const RGB_CHANNEL_COUNT: usize = 3;
/// RGBA 缓冲里红通道的下标。
const RED_INDEX: usize = 0;
/// RGBA 缓冲里绿通道的下标。
const GREEN_INDEX: usize = 1;
/// RGBA 缓冲里蓝通道的下标。
const BLUE_INDEX: usize = 2;

/// 把一帧 RGBA 快照编成 JPEG 字节。
///
/// 返回的 `String` 已带稳定错误码前缀（`INVALID_FRAME` / `IMAGE_ENCODE_FAILED`），
/// 命令层可以直接透传给前端。
pub fn encode_frame_jpeg(frame: &RdpFrame, quality: u8) -> Result<Vec<u8>, String> {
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

    let mut rgb = Vec::with_capacity(pixel_count * RGB_CHANNEL_COUNT);
    // 长度已经严格校验过，切出来的尾部一定为空，直接丢弃。
    let (pixels, _trailing) = frame.rgba.as_chunks::<BYTES_PER_PIXEL>();
    for pixel in pixels {
        rgb.push(pixel[RED_INDEX]);
        rgb.push(pixel[GREEN_INDEX]);
        rgb.push(pixel[BLUE_INDEX]);
    }
    let image = RgbImage::from_raw(u32::from(frame.width), u32::from(frame.height), rgb)
        .ok_or_else(|| "INVALID_FRAME: RGB 缓冲尺寸与桌面尺寸不匹配".to_owned())?;
    image_encode::encode_jpeg(&image, quality).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_encode::DEFAULT_JPEG_QUALITY;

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
}
