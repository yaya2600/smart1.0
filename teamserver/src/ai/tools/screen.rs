//! `screen_read`：低频单帧读屏。
//!
//! 与操作员看的 30 fps 远程桌面是两套东西：这里只按需取一张图，
//! 默认缩到 0.45 并转成 JPEG q75，把单次读屏压到几十 KB / 一千多 token。
//! 日常绝大多数工作走 `agent_exec` 拿 stdout，读屏只在任务明确要求
//! 「看看现在屏幕上是什么」时发生，单 run 硬上限
//! [`super::MAX_SCREEN_READ_PER_RUN`] 次。

use std::time::{SystemTime, UNIX_EPOCH};

use image::{DynamicImage, ExtendedColorType, ImageFormat as ContainerFormat, RgbImage};
use serde_json::{Value, json};

use crate::image_format::ImageFormat;

use super::super::session::SessionApi;
use super::super::types::{ToolError, ToolOutcome};
use super::{Args, DEFAULT_TASK_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS, exec, workspace};

/// 默认缩放系数：0.45，来自 V1 计划 §6.4 的 token 预算。
const DEFAULT_SCALE: f64 = 0.45;
/// 缩放系数下限：再小就看不清界面文字了。
const MIN_SCALE: f64 = 0.1;
/// 缩放系数上限：1.0 表示保持原尺寸。
const MAX_SCALE: f64 = 1.0;
/// 默认 JPEG 质量：75。
const DEFAULT_JPEG_QUALITY: u8 = 75;
/// JPEG 质量下限：低于 30 中文界面开始糊。
const MIN_JPEG_QUALITY: u8 = 30;
/// JPEG 质量上限：高于 95 体积涨得快但清晰度提升有限。
const MAX_JPEG_QUALITY: u8 = 95;
/// 输出单边上限：缩放后超过这个尺寸直接拒绝，避免 4K 图撑爆上下文。
const MAX_OUTPUT_EDGE: u32 = 4096;
/// `region` 单边上限：只做参数合法性检查，防止溢出。
const MAX_REGION_EDGE: u32 = 16_384;
/// 视觉不可用时截图的落盘子目录，位于工作区根目录下。
const FALLBACK_DIR: &str = "ai-screenshots";
/// 视觉不可用时给模型的提示语。
const VISION_UNAVAILABLE_HINT: &str =
    "当前模型不支持视觉输入，截图已存盘，请人工查看或改用文本命令核对界面";
/// 无视觉降级文件名的时间戳兜底值：取不到系统时间时用它，保证仍能落盘。
const FALLBACK_TIMESTAMP: u128 = 0;

/// 裁剪区域，坐标以原图像素为准，左上角为原点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    /// 左上角横坐标。
    x: u32,
    /// 左上角纵坐标。
    y: u32,
    /// 区域宽度，至少 1 像素。
    width: u32,
    /// 区域高度，至少 1 像素。
    height: u32,
}

/// 一次读屏的编码参数。
#[derive(Debug, Clone, Copy)]
struct EncodeOptions {
    /// 缩放系数，1.0 表示不缩放。
    scale: f64,
    /// JPEG 质量。
    quality: u8,
    /// 裁剪区域；`None` 表示整屏。
    region: Option<Region>,
}

/// 编码后的单帧。
#[derive(Debug)]
struct PreparedFrame {
    /// JPEG 字节。
    bytes: Vec<u8>,
    /// 输出宽度（缩放后）。
    width: u32,
    /// 输出高度（缩放后）。
    height: u32,
    /// 原图宽度；裁剪与缩放前，便于操作员核对坐标空间。
    source_width: u32,
    /// 原图高度；裁剪与缩放前。
    source_height: u32,
}

/// 执行一次 `screen_read`。
///
/// `vision` 为 `false` 时不返回图片块：截图照常编码并写到工作区，
/// 只把路径交给模型。这样「模型不支持看图」不会让整轮任务失败，
/// 操作员仍能拿到可查看的证据文件。
pub async fn run(api: &SessionApi, args: &Value, vision: bool) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let agent = reader.agent_id()?;
    let timeout = reader
        .optional_u64("timeout", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TASK_TIMEOUT_SECS);
    let scale = reader.optional_f64("scale", MIN_SCALE, MAX_SCALE)?.unwrap_or(DEFAULT_SCALE);
    let quality = reader
        .optional_u64("quality", u64::from(MIN_JPEG_QUALITY), u64::from(MAX_JPEG_QUALITY))?
        .unwrap_or(u64::from(DEFAULT_JPEG_QUALITY));
    // 上界已经在 optional_u64 里卡到 95，这里只做窄化。
    let quality =
        u8::try_from(quality).map_err(|_| ToolError::invalid("参数 `quality` 超出 u8 范围"))?;
    let region = parse_region(args)?;

    let captured = exec::capture(api, &agent, timeout).await?;
    let options = EncodeOptions { scale, quality, region };
    let frame = prepare(&captured.bytes, captured.format, options)?;

    let mime = "image/jpeg".to_owned();
    let payload = json!({
        "agent": agent,
        "task_id": captured.task_id,
        "request_id": format!("{:X}", captured.request_id),
        "loot_id": captured.loot_id,
        "mime_type": mime,
        "size_bytes": frame.bytes.len(),
        "source_mime": captured.format.content_type(),
        "source_bytes": captured.bytes.len(),
        "source_width": frame.source_width,
        "source_height": frame.source_height,
        "width": frame.width,
        "height": frame.height,
        "scale": scale,
        "quality": quality,
        "region": region.map(|region| json!({
            "x": region.x,
            "y": region.y,
            "width": region.width,
            "height": region.height,
        })),
    });
    if !vision {
        return fallback_outcome(payload, captured.loot_id, &frame.bytes);
    }
    Ok(ToolOutcome::with_image(payload, mime, &frame.bytes))
}

/// 无视觉能力时的降级：JPEG 写入工作区，返回路径而不是图片块。
fn fallback_outcome(
    mut payload: Value,
    loot_id: i64,
    bytes: &[u8],
) -> Result<ToolOutcome, ToolError> {
    let directory = workspace::workspace_root().join(FALLBACK_DIR);
    std::fs::create_dir_all(&directory).map_err(|error| {
        ToolError::api(
            "SCREEN_FALLBACK_WRITE_FAILED",
            format!("创建截图目录 {} 失败：{error}", directory.display()),
        )
    })?;
    let path = directory.join(format!("screen-{loot_id}-{}.jpg", timestamp_millis()));
    std::fs::write(&path, bytes).map_err(|error| {
        ToolError::api(
            "SCREEN_FALLBACK_WRITE_FAILED",
            format!("写入截图 {} 失败：{error}", path.display()),
        )
    })?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("path".to_owned(), json!(path.display().to_string()));
        object.insert("transport".to_owned(), json!("file"));
        object.insert("hint".to_owned(), json!(VISION_UNAVAILABLE_HINT));
    }
    Ok(ToolOutcome::text(payload))
}

/// 当前时间的毫秒时间戳，用于拼唯一文件名。
fn timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(FALLBACK_TIMESTAMP)
}

/// 解析可选的 `region` 参数。
fn parse_region(args: &Value) -> Result<Option<Region>, ToolError> {
    let Some(value) = args.get("region") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let object = value
        .as_object()
        .ok_or_else(|| ToolError::invalid("参数 `region` 必须是对象 {x,y,width,height}"))?;

    let x = region_field(object, "x")?;
    let y = region_field(object, "y")?;
    let width = region_field(object, "width")?;
    let height = region_field(object, "height")?;
    if width == 0 || height == 0 {
        return Err(ToolError::invalid("参数 `region.width` / `region.height` 必须大于 0"));
    }
    Ok(Some(Region { x, y, width, height }))
}

/// 读取 region 里的一个非负整数分量。
fn region_field(object: &serde_json::Map<String, Value>, key: &str) -> Result<u32, ToolError> {
    let raw = object
        .get(key)
        .ok_or_else(|| ToolError::invalid(format!("参数 `region` 缺少 `{key}`")))?
        .as_u64()
        .ok_or_else(|| ToolError::invalid(format!("参数 `region.{key}` 必须是非负整数")))?;
    let value = u32::try_from(raw)
        .map_err(|_| ToolError::invalid(format!("参数 `region.{key}` 超出 u32 范围：{raw}")))?;
    if value > MAX_REGION_EDGE {
        return Err(ToolError::invalid(format!(
            "参数 `region.{key}` 上限 {MAX_REGION_EDGE}，收到 {value}"
        )));
    }
    Ok(value)
}

/// 解码 → 裁剪 → 缩放 → JPEG 编码。
fn prepare(
    bytes: &[u8],
    format: ImageFormat,
    options: EncodeOptions,
) -> Result<PreparedFrame, ToolError> {
    let decoded = decode(bytes, format)?;
    // 原图尺寸必须在裁剪前取出：降级路径和报错信息都按这个坐标空间描述。
    let source_width = decoded.width();
    let source_height = decoded.height();
    let cropped = match options.region {
        Some(region) => crop(&decoded, region)?,
        None => decoded,
    };
    let (target_width, target_height) =
        scaled_dimensions(cropped.width(), cropped.height(), options.scale)?;
    if target_width > MAX_OUTPUT_EDGE || target_height > MAX_OUTPUT_EDGE {
        return Err(ToolError::invalid(format!(
            "缩放后尺寸 {target_width}x{target_height} 超过单边上限 {MAX_OUTPUT_EDGE}，请缩小 scale 或给 region"
        )));
    }
    // Triangle 在缩小 2~3 倍时质量与速度平衡最好；缩到 0.45 属于这个区间。
    let resized = if target_width == cropped.width() && target_height == cropped.height() {
        cropped
    } else {
        cropped.resize_exact(target_width, target_height, image::imageops::FilterType::Triangle)
    };
    let rgb = resized.to_rgb8();
    let bytes = encode_jpeg(&rgb, options.quality)?;
    Ok(PreparedFrame {
        bytes,
        width: target_width,
        height: target_height,
        source_width,
        source_height,
    })
}

/// 按魔数选择解码器；只接受项目 Agent 实际会产出的 PNG / BMP。
fn decode(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, ToolError> {
    let container = match format {
        ImageFormat::Png => ContainerFormat::Png,
        ImageFormat::Bmp => ContainerFormat::Bmp,
        ImageFormat::Unknown => {
            return Err(ToolError::api("UNSUPPORTED_IMAGE", "截图字节既不是 PNG 也不是 BMP"));
        }
    };
    image::load_from_memory_with_format(bytes, container)
        .map_err(|error| ToolError::api("IMAGE_DECODE_FAILED", format!("截图解码失败：{error}")))
}

/// 按 region 裁剪；越界时给出原图尺寸方便调用方修正。
fn crop(image: &DynamicImage, region: Region) -> Result<DynamicImage, ToolError> {
    let right = region
        .x
        .checked_add(region.width)
        .ok_or_else(|| ToolError::invalid("参数 `region` 坐标溢出"))?;
    let bottom = region
        .y
        .checked_add(region.height)
        .ok_or_else(|| ToolError::invalid("参数 `region` 坐标溢出"))?;
    if right > image.width() || bottom > image.height() {
        return Err(ToolError::invalid(format!(
            "region 越界：原图 {}x{}，请求右下角 {right}x{bottom}",
            image.width(),
            image.height()
        )));
    }
    Ok(image.crop_imm(region.x, region.y, region.width, region.height))
}

/// 按缩放系数算出目标尺寸，两边都至少 1 像素。
fn scaled_dimensions(width: u32, height: u32, scale: f64) -> Result<(u32, u32), ToolError> {
    let width = scaled_edge(width, scale)?;
    let height = scaled_edge(height, scale)?;
    Ok((width, height))
}

/// 单边缩放；四舍五入后至少夹到 1 像素。
///
/// 小图上 0.1 这类系数会把边长算到 0；直接报错会让「只截一小块」的
/// 合法请求无谓失败，所以下限夹到 1，保证输出至少 1x1。
fn scaled_edge(edge: u32, scale: f64) -> Result<u32, ToolError> {
    let value = (f64::from(edge) * scale).round();
    if !value.is_finite() {
        return Err(ToolError::invalid(format!("缩放系数 {scale} 不是有限数字")));
    }
    if value > f64::from(u32::MAX) {
        return Err(ToolError::invalid("缩放结果超出 u32 范围"));
    }
    Ok((value.max(1.0)) as u32)
}

/// 编码成 JPEG；质量由调用方给定。
fn encode_jpeg(rgb: &RgbImage, quality: u8) -> Result<Vec<u8>, ToolError> {
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
    encoder.encode(rgb.as_raw(), rgb.width(), rgb.height(), ExtendedColorType::Rgb8).map_err(
        |error| ToolError::api("IMAGE_ENCODE_FAILED", format!("JPEG 编码失败：{error}")),
    )?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一张纯色 BMP，供解码 / 裁剪 / 缩放测试使用。
    fn sample_bmp(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_pixel(width, height, image::Rgb([20, 40, 60]));
        let mut bytes = Vec::new();
        image::codecs::bmp::BmpEncoder::new(&mut bytes)
            .encode(image.as_raw(), width, height, ExtendedColorType::Rgb8)
            .expect("测试用 BMP 编码不应失败");
        bytes
    }

    /// 缺省参数只缩放不改尺寸语义：400x300 × 0.45 = 180x135。
    #[test]
    fn default_scale_halves_roughly() {
        let (width, height) = scaled_dimensions(400, 300, DEFAULT_SCALE).expect("尺寸应合法");
        assert_eq!((width, height), (180, 135));
    }

    /// 极小图缩放后仍然至少 1 像素。
    #[test]
    fn scale_never_collapses_to_zero() {
        let (width, height) = scaled_dimensions(2, 2, MIN_SCALE).expect("尺寸应合法");
        assert_eq!((width, height), (1, 1));
    }

    /// 完整流程：BMP 解码 → 裁剪 → 缩放 → JPEG。
    #[test]
    fn prepare_crops_scales_and_encodes() {
        let bmp = sample_bmp(200, 100);
        let options = EncodeOptions {
            scale: 0.5,
            quality: DEFAULT_JPEG_QUALITY,
            region: Some(Region { x: 0, y: 0, width: 100, height: 100 }),
        };
        let frame = prepare(&bmp, ImageFormat::Bmp, options).expect("应成功编码");
        assert_eq!((frame.width, frame.height), (50, 50));
        // 原图尺寸必须保留裁剪前的值：200x100 源图裁 100x100 再缩 0.5。
        assert_eq!((frame.source_width, frame.source_height), (200, 100));
        assert!(frame.bytes.starts_with(&[0xFF, 0xD8]), "JPEG 必须以 FFD8 开头");
    }

    /// 无视觉能力时截图必须落盘，并返回路径而不是图片块。
    #[test]
    fn fallback_writes_file_and_returns_path() {
        let payload = json!({ "agent": "abc123", "loot_id": "L1" });
        let outcome = fallback_outcome(payload, 1, &[0xFF, 0xD8, 0xFF]).expect("应成功落盘");
        assert_eq!(outcome.content.len(), 1, "降级路径不应返回图片块");

        let path = outcome.structured["path"].as_str().expect("payload 必须带 path");
        // 落盘位置由工作区决定，测试里只断言文件真的存在且内容一致。
        let written = std::fs::read(path).expect("截图文件必须存在");
        assert_eq!(written, vec![0xFF, 0xD8, 0xFF]);
        assert_eq!(outcome.structured["transport"], json!("file"));
        assert_eq!(outcome.structured["hint"], json!(VISION_UNAVAILABLE_HINT));

        let _ = std::fs::remove_file(path);
    }

    /// region 越界必须报错，且错误里带原图尺寸。
    #[test]
    fn crop_rejects_out_of_bounds() {
        let bmp = sample_bmp(64, 64);
        let options = EncodeOptions {
            scale: 1.0,
            quality: DEFAULT_JPEG_QUALITY,
            region: Some(Region { x: 60, y: 0, width: 10, height: 10 }),
        };
        let error = prepare(&bmp, ImageFormat::Bmp, options).expect_err("越界应失败");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("64x64"), "错误应带原图尺寸：{}", error.message);
    }

    /// 未知字节不能当图解码。
    #[test]
    fn decode_rejects_unknown_container() {
        let error = decode(b"not an image", ImageFormat::Unknown).expect_err("应失败");
        assert_eq!(error.code, "UNSUPPORTED_IMAGE");
    }

    /// region 解析：缺字段、零宽、非整数都要报错。
    #[test]
    fn parse_region_validates_shape() {
        assert!(parse_region(&json!({})).expect("缺省应通过").is_none());
        assert!(parse_region(&json!({ "region": Value::Null })).expect("null 应通过").is_none());

        let parsed = parse_region(&json!({
            "region": { "x": 1, "y": 2, "width": 3, "height": 4 }
        }))
        .expect("完整对象应通过")
        .expect("应返回 Some");
        assert_eq!(parsed, Region { x: 1, y: 2, width: 3, height: 4 });

        assert!(
            parse_region(&json!({ "region": { "x": 0, "y": 0, "width": 0, "height": 4 } }))
                .is_err()
        );
        assert!(parse_region(&json!({ "region": { "x": 0, "y": 0, "width": 4 } })).is_err());
        assert!(parse_region(&json!({ "region": "0,0,10,10" })).is_err());
    }
}
