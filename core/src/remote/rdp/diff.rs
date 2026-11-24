//! 画面差异计算：给 AI 判定「动作之后画面到底变没变」。
//!
//! 为什么不复用 `ai::perception`：分层铁律要求 L3（远程业务）不能向上依赖 L4（AI 编排）。
//! 这里只做最小必要的事——按 RGBA 四字节逐像素比对，返回矩形内变化像素的占比。
//! 判定阈值由调用方（[`crate::remote::rdp_registry`]）决定，本模块只给原始比例。

use super::frame::{BYTES_PER_PIXEL, RdpFrame};

/// 像素矩形：`(x, y, width, height)`，坐标原点在左上角，单位像素。
pub type PixelRect = (u16, u16, u16, u16);

/// 差异计算失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffError {
    /// 两帧尺寸不同，无法逐像素比较；调用方应把尺寸变化直接当作「画面已变化」。
    SizeMismatch {
        /// 基准帧尺寸（宽, 高）。
        left: (u16, u16),
        /// 当前帧尺寸（宽, 高）。
        right: (u16, u16),
    },
    /// 帧内 RGBA 缓冲区长度与宽高不符，说明这帧本身是坏的。
    BadBuffer,
}

impl std::fmt::Display for DiffError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // 两个尺寸都写出来，便于在日志里回溯是哪一步换了分辨率。
            Self::SizeMismatch { left, right } => {
                write!(formatter, "两帧尺寸不同：{}x{} 与 {}x{}", left.0, left.1, right.0, right.1)
            }
            Self::BadBuffer => write!(formatter, "帧缓冲区长度与宽高不符"),
        }
    }
}

impl std::error::Error for DiffError {}

/// 计算两张同尺寸帧在矩形内的变化像素占比，取值 `0.0..=1.0`。
///
/// - `rect` 为 `None` 时比较整帧；超出画面的部分自动裁到两帧交集。
/// - 交集为空（矩形整个落在画面外）返回 `0.0`，不报错：调用方传了个无关区域，
///   语义上就是「这块没变化」。
/// - 尺寸不同直接返回 [`DiffError::SizeMismatch`]；是否算「变了」由调用方决定。
pub fn changed_ratio(
    baseline: &RdpFrame,
    current: &RdpFrame,
    rect: Option<PixelRect>,
) -> Result<f32, DiffError> {
    if baseline.width != current.width || baseline.height != current.height {
        return Err(DiffError::SizeMismatch {
            left: (baseline.width, baseline.height),
            right: (current.width, current.height),
        });
    }
    let expected = usize::from(baseline.width)
        .saturating_mul(usize::from(baseline.height))
        .saturating_mul(BYTES_PER_PIXEL);
    if baseline.rgba.len() != expected || current.rgba.len() != expected {
        return Err(DiffError::BadBuffer);
    }

    let (x0, y0, x1, y1) = clip_rect(baseline.width, baseline.height, rect);
    let area = usize::from(x1 - x0) * usize::from(y1 - y0);
    if area == 0 {
        return Ok(0.0);
    }

    let mut changed_pixels: usize = 0;
    let row_bytes = usize::from(baseline.width) * BYTES_PER_PIXEL;
    for y in y0..y1 {
        let row_start = usize::from(y) * row_bytes;
        for x in x0..x1 {
            let offset = row_start + usize::from(x) * BYTES_PER_PIXEL;
            // 四字节全等才算未变：RDP 的 alpha 位偶尔抖动，但真变化必然伴随 RGB 至少一位。
            if baseline.rgba[offset..offset + BYTES_PER_PIXEL]
                != current.rgba[offset..offset + BYTES_PER_PIXEL]
            {
                changed_pixels += 1;
            }
        }
    }
    Ok(changed_pixels as f32 / area as f32)
}

/// 把矩形裁到 `0..=width` / `0..=height`，返回半开区间 `(x0, y0, x1, y1)`。
fn clip_rect(width: u16, height: u16, rect: Option<PixelRect>) -> (u16, u16, u16, u16) {
    let Some((x, y, w, h)) = rect else {
        return (0, 0, width, height);
    };
    // 用 saturating 加法先挡溢出，再夹上界：远端桌面最大 8192，u16 足够，但调用方
    // 可能传任意值，不能让 `x + w` 在 debug 下 panic。
    let x0 = x.min(width);
    let y0 = y.min(height);
    let x1 = x.saturating_add(w).min(width);
    let y1 = y.saturating_add(h).min(height);
    if x1 <= x0 || y1 <= y0 {
        return (0, 0, 0, 0);
    }
    (x0, y0, x1, y1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一帧纯色画面，长度严格正确。
    fn frame(width: u16, height: u16, value: u8, sequence: u64) -> RdpFrame {
        let length = usize::from(width) * usize::from(height) * BYTES_PER_PIXEL;
        RdpFrame::new(width, height, vec![value; length], sequence).expect("长度正确")
    }

    #[test]
    fn identical_frames_have_zero_ratio() {
        let left = frame(4, 4, 7, 1);
        let right = frame(4, 4, 7, 2);
        assert_eq!(changed_ratio(&left, &right, None).expect("同尺寸"), 0.0);
    }

    #[test]
    fn fully_different_frames_have_one() {
        let left = frame(4, 4, 0, 1);
        let right = frame(4, 4, 255, 2);
        assert_eq!(changed_ratio(&left, &right, None).expect("同尺寸"), 1.0);
    }

    #[test]
    fn rect_limits_comparison() {
        let left = frame(4, 4, 0, 1);
        let mut right = frame(4, 4, 0, 2);
        // 只改左上角 (0,0) 这一像素：整帧比例 1/16，限定 1x1 矩形则为 1.0。
        for byte in &mut right.rgba[0..BYTES_PER_PIXEL] {
            *byte = 9;
        }
        let whole = changed_ratio(&left, &right, None).expect("同尺寸");
        assert!((whole - 1.0 / 16.0).abs() < f32::EPSILON, "整帧比例应为 1/16，实际 {whole}");
        let one_pixel = changed_ratio(&left, &right, Some((0, 0, 1, 1))).expect("同尺寸");
        assert_eq!(one_pixel, 1.0);
        let elsewhere = changed_ratio(&left, &right, Some((2, 2, 2, 2))).expect("同尺寸");
        assert_eq!(elsewhere, 0.0);
    }

    #[test]
    fn size_mismatch_is_reported() {
        let left = frame(2, 2, 0, 1);
        let right = frame(3, 2, 0, 2);
        assert!(matches!(changed_ratio(&left, &right, None), Err(DiffError::SizeMismatch { .. })));
    }

    #[test]
    fn rect_outside_frame_becomes_empty() {
        let left = frame(2, 2, 0, 1);
        let right = frame(2, 2, 1, 2);
        assert_eq!(changed_ratio(&left, &right, Some((10, 10, 5, 5))).expect("同尺寸"), 0.0);
        // 部分越界按交集算：(1,1,4,4) 与 2x2 的交集是 (1,1,2,2)，即右下角 1 像素。
        assert_eq!(changed_ratio(&left, &right, Some((1, 1, 4, 4))).expect("同尺寸"), 1.0);
    }
}
