//! 感知阶梯：把一帧 RGBA 画面按五档（rung 0..4）压成模型可读的产物。
//!
//! 设计定稿见 `docs/refactor/AI-REMOTE-DESIGN.md` §4。本模块只做纯计算：
//! 输入是内存里的 `FrameView` 与脏矩形列表，输出是 JPEG 字节或 JSON 占位；
//! 不碰网络、数据库与 Tauri，也不做 OCR（文字识别交给模型自己看像素）。
//!
//! 两道硬预算（最大镜像像素数、最大总字节数）只负责拒绝，不负责降级：
//! 超预算一律返回 `BudgetRefused`，由调用方或模型自己决定换 rung、缩小区域。

use std::fmt;

use image::RgbImage;
use image::imageops::FilterType;
use tracing::{debug, warn};

use smartlink_image::image_encode::{DEFAULT_JPEG_QUALITY, encode_jpeg};

/// 感知模块日志目标；与 AI 运行期统一，便于按 `smartlink_ai` 过滤。
const LOG_TARGET: &str = "smartlink_ai";

/// rung 0 / 1 的响应类型：只有状态与矩形，没有像素。
const JSON_MIME: &str = "application/json";
/// 编码成功后的响应类型。
const JPEG_MIME: &str = "image/jpeg";

/// 感知阶梯档位。
///
/// 数字就是工单里的 rung 编号，日志、前端与模型提示共用同一套编号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rung {
    /// 0：只回状态（窗口标题、分辨率、焦点控件由上层填），不编码像素。
    Status = 0,
    /// 1：只回脏矩形列表（坐标 + 变化面积），不编码像素。
    DirtyRects = 1,
    /// 2：整帧等比缩小到长边 `DOWNSCALED_LONG_EDGE` 后编码，用于粗定位。
    Downscaled = 2,
    /// 3：按 `region` 原分辨率裁剪后编码，用于精读某一区域。
    RegionCrop = 3,
    /// 4：按脏矩形并集原分辨率裁剪后编码；默认档，绝大多数操作走这里。
    DirtyCrop = 4,
}

/// 默认档位：变化区域原分辨率裁剪。
pub const DEFAULT_RUNG: Rung = Rung::DirtyCrop;
/// 默认缩放系数：1.0，表示裁剪后不再缩放。
pub const DEFAULT_SCALE: f32 = 1.0;
/// rung 2 的长边上限：模型粗定位时 1024 足够看清布局。
pub const DOWNSCALED_LONG_EDGE: u32 = 1024;
/// 单帧最大镜像像素数：4,000,000。
///
/// 按 1080p 单屏约 2.07M 像素、留一倍余量；4K 整帧（约 8.29M 像素）会被
/// 直接拒绝，迫使调用方改用 rung 3 / 4 的区域裁剪。
pub const MAX_MIRROR_PIXELS: u64 = 4_000_000;
/// 单次工具返回的最大字节数：6,000,000。
///
/// 单次工具返回上限，避免撑爆上下文；超限时整帧丢弃，不截断、不降质重编。
pub const MAX_TOTAL_BYTES: u64 = 6_000_000;
/// RGBA8888 每像素通道数：R、G、B、A 四个字节。
pub const RGBA_CHANNELS: usize = 4;

impl Default for Rung {
    fn default() -> Self {
        DEFAULT_RUNG
    }
}

impl Rung {
    /// 把 0..=4 的数字转成档位；越界返回 `None`，供工具层校验模型传参。
    pub const fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Status,
            1 => Self::DirtyRects,
            2 => Self::Downscaled,
            3 => Self::RegionCrop,
            4 => Self::DirtyCrop,
            _ => return None,
        })
    }
}

/// 一帧待处理画面；像素由 agent 截图回调提供，本模块只读。
#[derive(Clone)]
pub struct FrameView {
    /// 帧宽度，单位是像素。
    pub width: u16,
    /// 帧高度，单位是像素。
    pub height: u16,
    /// RGBA8888 像素，行优先，长度必须是 `width * height * RGBA_CHANNELS`。
    pub rgba: Vec<u8>,
}

impl fmt::Debug for FrameView {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 不打印像素内容：一帧几十 MB，既刷屏，也可能带出屏幕上的敏感信息。
        formatter
            .debug_struct("FrameView")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rgba_len", &self.rgba.len())
            .finish()
    }
}

/// 以左上角为原点的像素矩形，坐标空间是原帧。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// 左上角横坐标，单位像素。
    pub x: u16,
    /// 左上角纵坐标，单位像素。
    pub y: u16,
    /// 宽度，单位像素；0 视为空矩形。
    pub width: u16,
    /// 高度，单位像素；0 视为空矩形。
    pub height: u16,
}

impl Rect {
    /// 裁剪到帧内：与 `[0, frame_width) x [0, frame_height)` 求交。
    ///
    /// 返回 `None` 表示矩形与帧没有交集（含宽或高为 0 的情况）。
    pub fn clamp_to_frame(&self, frame_width: u16, frame_height: u16) -> Option<Self> {
        let left = u32::from(self.x);
        let top = u32::from(self.y);
        let right = left + u32::from(self.width);
        let bottom = top + u32::from(self.height);
        let clipped_right = right.min(u32::from(frame_width));
        let clipped_bottom = bottom.min(u32::from(frame_height));
        if left >= clipped_right || top >= clipped_bottom {
            return None;
        }
        Some(Self {
            x: self.x,
            y: self.y,
            width: (clipped_right - left) as u16,
            height: (clipped_bottom - top) as u16,
        })
    }
}

/// 求矩形列表的并集包围盒；空列表或全是空矩形时返回 `None`。
///
/// 宽或高为 0 的矩形会被跳过。输入允许带越界坐标，因此结果也可能落在帧外；
/// 调用方应先 `clamp_to_frame` 再使用。这里把尺寸压到 `u16::MAX` 以内，
/// 只防算术溢出，不做帧内裁剪。
pub fn union_all(rects: &[Rect]) -> Option<Rect> {
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for rect in rects {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        found = true;
        let left = u32::from(rect.x);
        let top = u32::from(rect.y);
        let right = left + u32::from(rect.width);
        let bottom = top + u32::from(rect.height);
        min_x = min_x.min(left);
        min_y = min_y.min(top);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
    }
    if !found {
        return None;
    }
    let width = (max_x - min_x).min(u32::from(u16::MAX)) as u16;
    let height = (max_y - min_y).min(u32::from(u16::MAX)) as u16;
    Some(Rect {
        x: min_x.min(u32::from(u16::MAX)) as u16,
        y: min_y.min(u32::from(u16::MAX)) as u16,
        width,
        height,
    })
}

/// 一次感知请求。
#[derive(Debug, Clone, Copy)]
pub struct PerceptionRequest {
    /// 走哪一档；模型不指定时用 `DEFAULT_RUNG`。
    pub rung: Rung,
    /// 输出缩放系数，只作用于 rung 2/3/4 的最终尺寸；1.0 表示不缩放。
    pub scale: f32,
    /// rung 3 的裁剪区域；`None` 表示整帧。rung 4 忽略该字段。
    pub region: Option<Rect>,
}

impl Default for PerceptionRequest {
    fn default() -> Self {
        Self { rung: DEFAULT_RUNG, scale: DEFAULT_SCALE, region: None }
    }
}

/// 一次感知产物。
pub struct PerceptionOutput {
    /// 响应 MIME：rung 0/1 是 `application/json`，其余是 `image/jpeg`。
    pub mime: &'static str,
    /// 编码后的字节；rung 0/1 为空。
    pub bytes: Vec<u8>,
    /// 输出宽度（含缩放），单位像素。
    pub width: u16,
    /// 输出高度（含缩放），单位像素。
    pub height: u16,
    /// 实际使用的档位。
    pub rung: Rung,
    /// 这张产物在原帧坐标空间覆盖的区域，供上层把模型坐标映射回屏幕。
    pub covered: Vec<Rect>,
}

impl fmt::Debug for PerceptionOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 同样不打印字节内容，只报长度。
        formatter
            .debug_struct("PerceptionOutput")
            .field("mime", &self.mime)
            .field("bytes_len", &self.bytes.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("rung", &self.rung)
            .field("covered", &self.covered)
            .finish()
    }
}

/// 感知失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerceptionError {
    /// 超预算：`requested_pixels` 是输出像素数（字节闸门触发时是字节数），
    /// `limit_pixels` 是对应上限。触发时不会返回任何字节。
    BudgetRefused {
        /// 本次请求实际要生成的像素数或字节数。
        requested_pixels: u64,
        /// 对应闸门的上限。
        limit_pixels: u64,
    },
    /// 帧不可用：宽高为 0，或像素缓冲长度与尺寸不匹配。
    EmptyFrame,
    /// 裁剪区域无效：宽高为 0，或完全落在帧外。
    BadRegion,
    /// JPEG 编码失败，附带底层错误信息。
    Encode(String),
}

impl fmt::Display for PerceptionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetRefused { requested_pixels, limit_pixels } => write!(
                formatter,
                "感知预算超限：请求 {requested_pixels}，上限 {limit_pixels}（像素数或字节数，按触发的闸门而定）"
            ),
            Self::EmptyFrame => write!(
                formatter,
                "帧为空：宽高必须非零，且像素缓冲长度必须等于宽 × 高 × {RGBA_CHANNELS}"
            ),
            Self::BadRegion => {
                write!(formatter, "裁剪区域无效：宽高必须非零，且至少有一部分落在帧内")
            }
            Self::Encode(message) => write!(formatter, "JPEG 编码失败：{message}"),
        }
    }
}

impl std::error::Error for PerceptionError {}
/// RGB 每像素通道数：R、G、B 三个字节；JPEG 编码前丢掉 alpha。
const RGB_CHANNELS: usize = 3;

/// 校验帧尺寸与像素缓冲。
///
/// rung 0 / 1 只回状态与矩形，允许 `rgba` 为空，避免上层为了报个分辨率
/// 还要先拷一遍整帧；rung 2 / 3 / 4 要真正解码像素，缓冲长度必须精确匹配。
fn check_frame(frame: &FrameView, needs_pixels: bool) -> Result<(u32, u32), PerceptionError> {
    let width = u32::from(frame.width);
    let height = u32::from(frame.height);
    if width == 0 || height == 0 {
        return Err(PerceptionError::EmptyFrame);
    }
    if needs_pixels {
        let expected = (width as usize) * (height as usize) * RGBA_CHANNELS;
        if frame.rgba.len() != expected {
            return Err(PerceptionError::EmptyFrame);
        }
    }
    Ok((width, height))
}

/// 归一化缩放系数：非有限或非正数一律回退默认值并告警。
///
/// 模型偶尔会给出 `0`、`NaN` 或负值；直接报错会让一次读屏整体失败，
/// 回退 1.0 至少能交出一张原尺寸图，同时在日志里留下调用方的输入。
fn normalized_scale(scale: f32) -> f32 {
    if !scale.is_finite() || scale <= 0.0 {
        warn!(target: LOG_TARGET, scale, "缩放系数无效，回退默认值");
        DEFAULT_SCALE
    } else {
        scale
    }
}

/// 单边缩放：四舍五入后至少 1 像素，至多 `u16::MAX`。
///
/// 上限来自输出字段 `width` / `height` 的类型；超过上限的请求会在随后的
/// 像素预算闸门被拒绝，这里只负责把值夹进可表示范围。
fn scaled_edge(edge: u32, scale: f32) -> u16 {
    let value = (f64::from(edge) * f64::from(scale)).round();
    if !value.is_finite() || value < 1.0 {
        return 1;
    }
    if value > f64::from(u16::MAX) {
        return u16::MAX;
    }
    value as u16
}

/// rung 2 的基准尺寸：长边超过 `DOWNSCALED_LONG_EDGE` 时等比缩到该值。
///
/// 小图不放大：长边本来就不足 1024 时直接返回原尺寸，避免把 320x240 的小窗
/// 硬拉成 1024x768 反而糊成一片。
fn downscaled_base(width: u32, height: u32) -> (u32, u32) {
    let long_edge = width.max(height);
    if long_edge <= DOWNSCALED_LONG_EDGE {
        return (width, height);
    }
    let factor = f64::from(DOWNSCALED_LONG_EDGE) / f64::from(long_edge);
    let scale_one = |edge: u32| ((f64::from(edge) * factor).round().max(1.0)) as u32;
    (scale_one(width), scale_one(height))
}

/// 像素预算闸门：输出宽 × 高超过上限直接拒绝，不生成更小的替代图。
fn check_pixel_budget(width: u16, height: u16) -> Result<(), PerceptionError> {
    let requested_pixels = u64::from(width) * u64::from(height);
    if requested_pixels > MAX_MIRROR_PIXELS {
        return Err(PerceptionError::BudgetRefused {
            requested_pixels,
            limit_pixels: MAX_MIRROR_PIXELS,
        });
    }
    Ok(())
}

/// 字节预算闸门：编码结果超过上限直接拒绝，调用方不得使用任何半成品。
///
/// `requested_pixels` 字段在字节闸门触发时存放字节数；枚举只有一个计数位，
/// 错误信息里已写明「像素数或字节数，按触发的闸门而定」。
fn check_byte_budget(byte_len: usize) -> Result<(), PerceptionError> {
    let requested = byte_len as u64;
    if requested > MAX_TOTAL_BYTES {
        return Err(PerceptionError::BudgetRefused {
            requested_pixels: requested,
            limit_pixels: MAX_TOTAL_BYTES,
        });
    }
    Ok(())
}

/// 按原帧坐标裁剪出 RGB 图像；`rect` 必须已经裁剪进帧内。
fn crop_rgb(frame: &FrameView, rect: Rect) -> RgbImage {
    let width = usize::from(rect.width);
    let height = usize::from(rect.height);
    let frame_width = usize::from(frame.width);
    let mut rgb = Vec::with_capacity(width * height * RGB_CHANNELS);
    for row in 0..height {
        let source_y = usize::from(rect.y) + row;
        let row_base = (source_y * frame_width + usize::from(rect.x)) * RGBA_CHANNELS;
        for column in 0..width {
            let index = row_base + column * RGBA_CHANNELS;
            rgb.extend_from_slice(&frame.rgba[index..index + RGB_CHANNELS]);
        }
    }
    RgbImage::from_raw(u32::from(rect.width), u32::from(rect.height), rgb)
        .expect("裁剪缓冲长度由宽高精确计算，构建 RgbImage 不应失败")
}

/// 缩放到目标尺寸；尺寸相同则直接克隆，避免无谓的重采样。
fn resize_rgb(source: &RgbImage, width: u16, height: u16) -> RgbImage {
    if source.width() == u32::from(width) && source.height() == u32::from(height) {
        return source.clone();
    }
    // Triangle 在 2~3 倍缩小范围内质量与速度平衡最好，和 image_encode 保持一致。
    image::imageops::resize(source, u32::from(width), u32::from(height), FilterType::Triangle)
}

/// 走现有 `image_encode::encode_jpeg`，把底层 `ToolError` 映射成感知错误。
fn encode_rgb(rgb: &RgbImage) -> Result<Vec<u8>, PerceptionError> {
    encode_jpeg(rgb, DEFAULT_JPEG_QUALITY)
        .map_err(|error| PerceptionError::Encode(format!("{}: {}", error.code, error.message)))
}

/// 整帧矩形；宽高必须非零。
fn full_frame_rect(frame_width: u16, frame_height: u16) -> Rect {
    Rect { x: 0, y: 0, width: frame_width, height: frame_height }
}

/// 图像档位的统一流水线：裁剪 → 缩放 → 像素预算 → 编码 → 字节预算。
///
/// 顺序固定：裁剪坐标来自原帧，必须先裁后缩；像素预算放在编码前，
/// 避免为一张注定被拒的巨图白算 JPEG；字节预算必须在编码后，只有拿到
/// 真实体积才能判断。
fn render_image(
    frame: &FrameView,
    crop: Rect,
    base_width: u32,
    base_height: u32,
    scale: f32,
    rung: Rung,
    covered: Vec<Rect>,
) -> Result<PerceptionOutput, PerceptionError> {
    let scale = normalized_scale(scale);
    let output_width = scaled_edge(base_width, scale);
    let output_height = scaled_edge(base_height, scale);
    check_pixel_budget(output_width, output_height)?;
    let cropped = crop_rgb(frame, crop);
    let resized = resize_rgb(&cropped, output_width, output_height);
    let bytes = encode_rgb(&resized)?;
    check_byte_budget(bytes.len())?;
    debug!(
        target: LOG_TARGET,
        rung = rung as u8,
        width = output_width,
        height = output_height,
        bytes = bytes.len(),
        "感知图像产出完成"
    );
    Ok(PerceptionOutput {
        mime: JPEG_MIME,
        bytes,
        width: output_width,
        height: output_height,
        rung,
        covered,
    })
}

/// 按请求档位把一帧画面压成模型可读产物。
///
/// 两道预算只在超限时拒绝，绝不自动降级成更小的图：调用方（或模型）必须
/// 自己看到 `BudgetRefused` 后换 rung、缩小 region 或调小 scale。
pub fn perceive(
    frame: &FrameView,
    dirty: &[Rect],
    request: &PerceptionRequest,
) -> Result<PerceptionOutput, PerceptionError> {
    let rung = request.rung;
    let needs_pixels = matches!(rung, Rung::Downscaled | Rung::RegionCrop | Rung::DirtyCrop);
    let (frame_width, frame_height) = check_frame(frame, needs_pixels)?;

    match rung {
        Rung::Status => {
            // 状态字段（窗口标题、焦点控件）由上层填，本层只回尺寸与档位。
            debug!(
                target: LOG_TARGET,
                rung = rung as u8,
                width = frame_width,
                height = frame_height,
                "感知 rung 0：仅返回状态占位"
            );
            Ok(PerceptionOutput {
                mime: JSON_MIME,
                bytes: Vec::new(),
                width: frame.width,
                height: frame.height,
                rung,
                covered: Vec::new(),
            })
        }
        Rung::DirtyRects => {
            // 越界矩形裁到帧内，完全出界的丢弃；上层据此把模型坐标映射回屏幕。
            let covered: Vec<Rect> = dirty
                .iter()
                .filter_map(|rect| rect.clamp_to_frame(frame.width, frame.height))
                .collect();
            debug!(
                target: LOG_TARGET,
                rung = rung as u8,
                width = frame_width,
                height = frame_height,
                rects = covered.len(),
                "感知 rung 1：仅返回脏矩形列表"
            );
            Ok(PerceptionOutput {
                mime: JSON_MIME,
                bytes: Vec::new(),
                width: frame.width,
                height: frame.height,
                rung,
                covered,
            })
        }
        Rung::Downscaled => {
            let full = full_frame_rect(frame.width, frame.height);
            let (base_width, base_height) = downscaled_base(frame_width, frame_height);
            render_image(frame, full, base_width, base_height, request.scale, rung, vec![full])
        }
        Rung::RegionCrop => {
            let crop = match request.region {
                Some(region) => region
                    .clamp_to_frame(frame.width, frame.height)
                    .ok_or(PerceptionError::BadRegion)?,
                None => full_frame_rect(frame.width, frame.height),
            };
            render_image(
                frame,
                crop,
                u32::from(crop.width),
                u32::from(crop.height),
                request.scale,
                rung,
                vec![crop],
            )
        }
        Rung::DirtyCrop => {
            let crop = match union_all(dirty) {
                Some(union) => union
                    .clamp_to_frame(frame.width, frame.height)
                    .ok_or(PerceptionError::BadRegion)?,
                None => {
                    // 脏矩形为空时退回整帧：至少让模型看到当前画面，
                    // 由它在下一轮自己缩小 region 或换 rung。
                    warn!(target: LOG_TARGET, "脏矩形为空，rung 4 退回整帧");
                    full_frame_rect(frame.width, frame.height)
                }
            };
            render_image(
                frame,
                crop,
                u32::from(crop.width),
                u32::from(crop.height),
                request.scale,
                rung,
                vec![crop],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 数字 0..=4 必须逐一映射到对应档位，越界值一律拒绝。
    #[test]
    fn rung_from_u8_covers_known_range() {
        for (value, expected) in [
            (0, Rung::Status),
            (1, Rung::DirtyRects),
            (2, Rung::Downscaled),
            (3, Rung::RegionCrop),
            (4, Rung::DirtyCrop),
        ] {
            assert_eq!(Rung::from_u8(value), Some(expected));
        }
        assert_eq!(Rung::from_u8(5), None);
        assert_eq!(Rung::from_u8(u8::MAX), None);
    }

    /// 造一帧纯色 RGBA 画面，颜色顺序是 R、G、B、A。
    fn solid_frame(width: u16, height: u16, color: [u8; 4]) -> FrameView {
        let mut rgba = Vec::with_capacity(usize::from(width) * usize::from(height) * RGBA_CHANNELS);
        for _ in 0..usize::from(width) * usize::from(height) {
            rgba.extend_from_slice(&color);
        }
        FrameView { width, height, rgba }
    }

    /// 左半红、右半蓝的帧，用于验证裁剪坐标是否落在正确的像素上。
    fn red_blue_frame(width: u16, height: u16) -> FrameView {
        let mut rgba = Vec::with_capacity(usize::from(width) * usize::from(height) * RGBA_CHANNELS);
        let half = width / 2;
        for _row in 0..height {
            for column in 0..width {
                if column < half {
                    rgba.extend_from_slice(&[255, 0, 0, 255]);
                } else {
                    rgba.extend_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        FrameView { width, height, rgba }
    }

    /// 解码 JPEG 产物，供像素级断言使用。
    fn decode_rgb(bytes: &[u8]) -> RgbImage {
        image::load_from_memory(bytes).expect("刚由 encode_jpeg 产出的字节应能解码").to_rgb8()
    }

    /// 缺省请求必须是 rung 4 / scale 1.0 / 无 region。
    #[test]
    fn default_request_is_rung4_scale1() {
        let request = PerceptionRequest::default();
        assert_eq!(request.rung, Rung::DirtyCrop);
        assert_eq!(Rung::default(), Rung::DirtyCrop);
        assert!((request.scale - 1.0).abs() < f32::EPSILON, "默认 scale 应为 1.0");
        assert_eq!(request.region, None);
    }

    /// rung 2 把长边压到 1024，并保持 16:9 宽高比。
    #[test]
    fn rung2_long_edge_is_1024_and_keeps_aspect() {
        let frame = solid_frame(1600, 900, [10, 20, 30, 255]);
        let request = PerceptionRequest { rung: Rung::Downscaled, ..PerceptionRequest::default() };
        let output = perceive(&frame, &[], &request).expect("rung 2 应成功编码");
        assert_eq!((output.width, output.height), (1024, 576));
        assert_eq!(output.mime, "image/jpeg");
        assert_eq!(output.covered, vec![Rect { x: 0, y: 0, width: 1600, height: 900 }]);
    }

    /// rung 3 必须裁到 region 指定的像素，而不是缩放后的坐标。
    #[test]
    fn rung3_crops_expected_pixel() {
        let frame = red_blue_frame(16, 16);
        let request = PerceptionRequest {
            rung: Rung::RegionCrop,
            scale: 1.0,
            region: Some(Rect { x: 8, y: 0, width: 8, height: 16 }),
        };
        let output = perceive(&frame, &[], &request).expect("rung 3 应成功编码");
        assert_eq!((output.width, output.height), (8, 16));
        let decoded = decode_rgb(&output.bytes);
        let pixel = decoded.get_pixel(0, 0);
        assert!(pixel[2] > 150, "裁剪区首像素应偏蓝，实际 {pixel:?}");
        assert!(pixel[0] < 100, "裁剪区首像素不应偏红，实际 {pixel:?}");
    }

    /// rung 4 多矩形取并集包围盒，输出尺寸等于包围盒。
    #[test]
    fn rung4_union_of_multiple_dirty_rects() {
        let frame = solid_frame(32, 32, [40, 40, 40, 255]);
        let dirty = vec![
            Rect { x: 0, y: 0, width: 10, height: 10 },
            Rect { x: 20, y: 20, width: 5, height: 5 },
        ];
        let request = PerceptionRequest::default();
        let output = perceive(&frame, &dirty, &request).expect("rung 4 应成功编码");
        assert_eq!((output.width, output.height), (25, 25));
        assert_eq!(output.covered, vec![Rect { x: 0, y: 0, width: 25, height: 25 }]);
    }

    /// dirty 为空时 rung 4 退回整帧，并保留整帧的 covered 便于坐标映射。
    #[test]
    fn rung4_empty_dirty_falls_back_to_full_frame() {
        let frame = solid_frame(8, 8, [5, 6, 7, 255]);
        let request = PerceptionRequest::default();
        let output = perceive(&frame, &[], &request).expect("空脏矩形应退回整帧");
        assert_eq!((output.width, output.height), (8, 8));
        assert_eq!(output.covered, vec![Rect { x: 0, y: 0, width: 8, height: 8 }]);
    }

    /// scale 只作用于最终输出尺寸：40x40 × 0.5 = 20x20。
    #[test]
    fn scale_half_halves_dimensions() {
        let frame = solid_frame(40, 40, [90, 90, 90, 255]);
        let request = PerceptionRequest { scale: 0.5, ..PerceptionRequest::default() };
        let output = perceive(&frame, &[], &request).expect("scale 0.5 应成功编码");
        assert_eq!((output.width, output.height), (20, 20));
        assert_eq!(output.covered, vec![Rect { x: 0, y: 0, width: 40, height: 40 }]);
    }

    /// 超像素预算必须返回 BudgetRefused，绝不生成更小的替代图。
    #[test]
    fn budget_refused_returns_no_bytes() {
        let frame = solid_frame(100, 100, [1, 2, 3, 255]);
        // 100 × 100 × 1000 = 65535 × 65535（封顶后）≈ 4.29e9 像素，远超 4M。
        let request = PerceptionRequest { rung: Rung::RegionCrop, scale: 1000.0, region: None };
        match perceive(&frame, &[], &request) {
            Err(PerceptionError::BudgetRefused { requested_pixels, limit_pixels }) => {
                assert!(requested_pixels > MAX_MIRROR_PIXELS);
                assert_eq!(limit_pixels, MAX_MIRROR_PIXELS);
            }
            other => panic!("应返回 BudgetRefused，实际 {other:?}"),
        }
    }

    /// 字节闸门是独立函数，直接验证「超限即拒绝」。
    #[test]
    fn byte_budget_refuses_oversize_payload() {
        let oversize = usize::try_from(MAX_TOTAL_BYTES).expect("字节上限应能放进 usize") + 1;
        match check_byte_budget(oversize) {
            Err(PerceptionError::BudgetRefused { requested_pixels, limit_pixels }) => {
                assert_eq!(requested_pixels, MAX_TOTAL_BYTES + 1);
                assert_eq!(limit_pixels, MAX_TOTAL_BYTES);
            }
            other => panic!("应返回 BudgetRefused，实际 {other:?}"),
        }
        assert!(check_byte_budget(usize::try_from(MAX_TOTAL_BYTES).expect("同上")).is_ok());
    }

    /// 越界 region 自动裁到帧内，covered 报告裁剪后的真实区域。
    #[test]
    fn out_of_bounds_region_is_clamped() {
        let frame = solid_frame(10, 10, [70, 80, 90, 255]);
        let request = PerceptionRequest {
            rung: Rung::RegionCrop,
            scale: 1.0,
            region: Some(Rect { x: 8, y: 8, width: 100, height: 100 }),
        };
        let output = perceive(&frame, &[], &request).expect("越界 region 应被裁剪");
        assert_eq!((output.width, output.height), (2, 2));
        assert_eq!(output.covered, vec![Rect { x: 8, y: 8, width: 2, height: 2 }]);
    }

    /// rung 0 / 1 都不编码像素，只回 JSON 占位与矩形。
    #[test]
    fn rung0_and_rung1_do_not_encode_pixels() {
        let frame = FrameView { width: 8, height: 8, rgba: Vec::new() };
        let status = perceive(
            &frame,
            &[],
            &PerceptionRequest { rung: Rung::Status, ..PerceptionRequest::default() },
        )
        .expect("rung 0 不需要像素");
        assert_eq!(status.mime, "application/json");
        assert!(status.bytes.is_empty());
        assert_eq!((status.width, status.height), (8, 8));
        assert!(status.covered.is_empty());

        let dirty = vec![
            Rect { x: 1, y: 1, width: 2, height: 2 },
            Rect { x: 100, y: 100, width: 2, height: 2 },
        ];
        let rects = perceive(
            &frame,
            &dirty,
            &PerceptionRequest { rung: Rung::DirtyRects, ..PerceptionRequest::default() },
        )
        .expect("rung 1 不需要像素");
        assert_eq!(rects.mime, "application/json");
        assert!(rects.bytes.is_empty());
        assert_eq!(rects.covered, vec![Rect { x: 1, y: 1, width: 2, height: 2 }]);
    }

    /// 像素档位拿到长度不匹配的缓冲必须报 EmptyFrame，不得读越界。
    #[test]
    fn mismatched_frame_buffer_is_rejected() {
        let frame = FrameView { width: 4, height: 4, rgba: vec![0; 4] };
        let error =
            perceive(&frame, &[], &PerceptionRequest::default()).expect_err("缓冲长度不匹配应失败");
        assert_eq!(error, PerceptionError::EmptyFrame);
    }

    /// 宽高为 0 的帧任何档位都不可用。
    #[test]
    fn zero_sized_frame_is_rejected() {
        let frame = FrameView { width: 0, height: 0, rgba: Vec::new() };
        let error =
            perceive(&frame, &[], &PerceptionRequest::default()).expect_err("零尺寸帧应失败");
        assert_eq!(error, PerceptionError::EmptyFrame);
    }
}
