//! `screen_read`：低频单帧读屏。
//!
//! 与操作员看的 30 fps 远程桌面是两套东西：这里只按需取一张图，
//! 默认缩到 0.45 并转成 JPEG q75，把单次读屏压到几十 KB / 一千多 token。
//! 日常绝大多数工作走 `agent_exec` 拿 stdout，读屏只在任务明确要求
//! 「看看现在屏幕上是什么」时发生，单 run 硬上限
//! [`super::MAX_SCREEN_READ_PER_RUN`] 次。
//!
//! 单进程形态下不再走会话 WebSocket：抓屏任务直接经 [`CoreDispatch`]
//! 投递给核心，图片从核心的 loot 读取接口取回。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::ai::types::{ToolError, ToolOutcome};

use super::exec;
use super::runtime::CoreDispatch;
use super::workspace;
use super::{Args, DEFAULT_TASK_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS};

mod encode;

use encode::{
    DEFAULT_JPEG_QUALITY, DEFAULT_SCALE, EncodeOptions, MAX_JPEG_QUALITY, MAX_SCALE,
    MIN_JPEG_QUALITY, MIN_SCALE, Region, prepare,
};

/// `region` 单边上限：只做参数合法性检查，防止溢出。
const MAX_REGION_EDGE: u32 = 16_384;
/// 视觉不可用时截图的落盘子目录，位于工作区根目录下。
const FALLBACK_DIR: &str = "ai-screenshots";
/// 视觉不可用时给模型的提示语。
const VISION_UNAVAILABLE_HINT: &str =
    "当前模型不支持视觉输入，截图已存盘，请人工查看或改用文本命令核对界面";
/// 无视觉降级文件名的时间戳兜底值：取不到系统时间时用它，保证仍能落盘。
const FALLBACK_TIMESTAMP: u128 = 0;

/// 执行一次 `screen_read`。
///
/// `vision` 为 `false` 时不返回图片块：截图照常编码并写到工作区，
/// 只把路径交给模型。这样「模型不支持看图」不会让整轮任务失败，
/// 操作员仍能拿到可查看的证据文件。
pub async fn run(
    core: &dyn CoreDispatch,
    args: &Value,
    vision: bool,
) -> Result<ToolOutcome, ToolError> {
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

    let captured = exec::capture(core, &agent, timeout).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
