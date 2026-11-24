//! `screen_read` 的参数解析与截图解码。
//!
//! 抽成单独模块只为让 `mod.rs` 守住单文件行数上限：这里全是纯函数，
//! 不碰 Core，也不做任何 I/O，便于直接单元测试。

use crate::ai::perception::{DEFAULT_RUNG, FrameView, Rect, Rung};
use crate::ai::types::ToolError;

use super::exec;

/// `region` 单边上限：只做参数合法性检查，防止尺寸溢出。
const MAX_REGION_EDGE: u32 = 16_384;
/// rung 取值说明，参数错误时原样带给模型。
const RUNG_HELP: &str = "rung 取值：0=只回状态 JSON；1=只回脏矩形 JSON；2=整帧缩到长边 1024；3=按 region 原分辨率裁剪；4=按脏矩形并集裁剪（默认）";

/// 把抓回来的 PNG/BMP 解成 RGBA8888 帧；尺寸超 u16 直接报错，不静默改图。
pub(super) fn decode_frame(captured: &exec::CapturedScreenshot) -> Result<FrameView, ToolError> {
    let source_mime = captured.format.content_type();
    let decoded = image::load_from_memory(&captured.bytes).map_err(|error| {
        ToolError::api(
            "SCREEN_DECODE_FAILED",
            format!("解码截图失败（{source_mime}，{} 字节）：{error}", captured.bytes.len()),
        )
    })?;
    let rgba = decoded.to_rgba8();
    let (raw_width, raw_height) = (rgba.width(), rgba.height());
    let Ok(width) = u16::try_from(raw_width) else {
        return Err(frame_too_large(raw_width, raw_height));
    };
    let Ok(height) = u16::try_from(raw_height) else {
        return Err(frame_too_large(raw_width, raw_height));
    };
    Ok(FrameView { width, height, rgba: rgba.into_raw() })
}

/// `u16` 上限是帧结构的硬边界；超限只能换更小的抓图区域，不能截断。
fn frame_too_large(width: u32, height: u32) -> ToolError {
    ToolError::api(
        "SCREEN_TOO_LARGE",
        format!("截图尺寸 {width}×{height} 超出 u16 上限 65535，无法处理"),
    )
}

/// 解析可选的 `rung`：缺省取 perception 默认档 4。
pub(super) fn parse_rung(args: &serde_json::Value) -> Result<Rung, ToolError> {
    let Some(value) = args.get("rung") else { return Ok(DEFAULT_RUNG) };
    if value.is_null() {
        return Ok(DEFAULT_RUNG);
    }
    let raw = value.as_u64().ok_or_else(|| {
        ToolError::invalid(format!("参数 `rung` 必须是 0..=4 的整数；{RUNG_HELP}"))
    })?;
    let rung = u8::try_from(raw).ok().and_then(Rung::from_u8).ok_or_else(|| {
        ToolError::invalid(format!("参数 `rung` 超出范围（收到 {raw}）；{RUNG_HELP}"))
    })?;
    Ok(rung)
}

/// 解析可选的 `region`；非 rung 3 档位也允许传入，由 perception 忽略。
pub(super) fn parse_region(args: &serde_json::Value) -> Result<Option<Rect>, ToolError> {
    let Some(value) = args.get("region") else { return Ok(None) };
    if value.is_null() {
        return Ok(None);
    }
    let object = value
        .as_object()
        .ok_or_else(|| ToolError::invalid("参数 `region` 必须是对象 {x,y,width,height}"))?;
    let x = region_edge(object, "x")?;
    let y = region_edge(object, "y")?;
    let width = region_edge(object, "width")?;
    let height = region_edge(object, "height")?;
    if width == 0 || height == 0 {
        return Err(ToolError::invalid("参数 `region.width` / `region.height` 必须大于 0"));
    }
    Ok(Some(Rect { x, y, width, height }))
}

/// 读取 region 里的一个非负整数分量，上界 `MAX_REGION_EDGE`。
fn region_edge(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<u16, ToolError> {
    let raw = object
        .get(key)
        .ok_or_else(|| ToolError::invalid(format!("参数 `region` 缺少 `{key}`")))?
        .as_u64()
        .ok_or_else(|| ToolError::invalid(format!("参数 `region.{key}` 必须是非负整数")))?;
    if raw > u64::from(MAX_REGION_EDGE) {
        return Err(ToolError::invalid(format!(
            "参数 `region.{key}` 上限 {MAX_REGION_EDGE}，收到 {raw}"
        )));
    }
    // 上界已卡到 16384，窄化到 u16 不会失败。
    Ok(raw as u16)
}
