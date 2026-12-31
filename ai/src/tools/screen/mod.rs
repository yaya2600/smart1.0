//! `screen_read`：低频单帧读屏。
//!
//! 抓图与解码仍在本工具完成；缩放 / 裁剪 / JPEG 统一交给
//! [`crate::perception`]，不再维护第二套像素路径。模型用 `rung`
//! 自己选档：0/1 只回 JSON，2 缩到长边 1024，3 按 region 裁剪，
//! 4（默认）按脏矩形并集裁剪。本工具没有帧间差分源，rung 4 的脏矩形
//! 恒为空，按既定行为退回整帧。单 run 硬上限 [`super::MAX_SCREEN_READ_PER_RUN`] 次。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tracing::debug;

use crate::perception::{self, DEFAULT_SCALE, PerceptionError, PerceptionRequest, Rect, Rung};
use crate::types::{ToolError, ToolOutcome};

use super::exec;
use super::runtime::CoreDispatch;
use super::workspace;
use super::{Args, DEFAULT_TASK_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS};

mod decode;
mod expect;
mod input_driver;
mod plan;
mod plan_run;

use decode::{decode_frame, parse_region, parse_rung};

/// 感知模块日志目标，与 AI 运行期统一，便于按 `smartlink_ai` 过滤。
const LOG_TARGET: &str = "smartlink_ai";
/// 缩放下界 0.05：再小画面已无可辨认信息；perception 默认 1.0。
const MIN_SCALE: f32 = 0.05;
/// 缩放上界 4.0：允许放大，但更大只徒增像素与预算压力；rung 2 已缩到长边 1024。
const MAX_SCALE: f32 = 4.0;
/// rung 0 的提示：状态 JSON 不含像素。
const STATUS_HINT: &str = "当前只返回状态，不含画面；要看画面请用 rung 2 或 3";
/// rung 1 的提示：本工具不做帧间比对。
const DIRTY_HINT: &str = "脏矩形为空表示本工具不做帧间比对；要看具体区域请用 rung 3 指定 region";
/// 视觉不可用时截图的落盘子目录，位于工作区根目录下。
const FALLBACK_DIR: &str = "ai-screenshots";
/// 视觉不可用时给模型的提示语。
const VISION_UNAVAILABLE_HINT: &str =
    "当前模型不支持视觉输入，截图已存盘，请人工查看或改用文本命令核对界面";
/// 无视觉降级文件名的时间戳兜底值：取不到系统时间时用它，保证仍能落盘。
const FALLBACK_TIMESTAMP: u128 = 0;

/// 执行一次 `screen_read`。
///
/// `vision` 为 `false` 时抓图照常进行，但产物写到工作区，只把路径交给模型，
/// 这样「模型不支持看图」不会让整轮任务失败。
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
    // rung 0/1 不编码像素，scale / region 即使传入也会被 perception 忽略。
    let rung = parse_rung(args)?;
    let scale = reader
        .optional_f64("scale", f64::from(MIN_SCALE), f64::from(MAX_SCALE))?
        .unwrap_or(f64::from(DEFAULT_SCALE)) as f32;
    let region = parse_region(args)?;

    let captured = exec::capture(core, &agent, timeout).await?;
    let frame = decode_frame(&captured)?;
    debug!(
        target: LOG_TARGET,
        rung = rung as u8,
        width = frame.width,
        height = frame.height,
        source_bytes = captured.bytes.len(),
        "读屏抓图解码完成"
    );

    let request = PerceptionRequest { rung, scale, region };
    // 本工具没有帧间差分源，脏矩形恒为空；rung 4 按既定行为退回整帧。
    let output = perception::perceive(&frame, &[], &request).map_err(map_perception_error)?;
    debug!(
        target: LOG_TARGET,
        rung = output.rung as u8,
        width = output.width,
        height = output.height,
        bytes = output.bytes.len(),
        covered = output.covered.len(),
        "读屏感知完成"
    );

    let payload = json!({
        "agent": agent,
        "task_id": captured.task_id,
        "request_id": format!("{:X}", captured.request_id),
        "loot_id": captured.loot_id,
        "rung": output.rung as u8,
        "source_mime": captured.format.content_type(),
        "source_bytes": captured.bytes.len(),
        "source_width": frame.width,
        "source_height": frame.height,
        "width": output.width,
        "height": output.height,
        "covered": covered_json(&output.covered),
        "mime_type": output.mime,
        "size_bytes": output.bytes.len(),
    });

    if matches!(output.rung, Rung::Status | Rung::DirtyRects) {
        let hint = if output.rung == Rung::Status { STATUS_HINT } else { DIRTY_HINT };
        let mut payload = payload;
        if let Some(object) = payload.as_object_mut() {
            object.insert("hint".to_owned(), json!(hint));
        }
        return Ok(ToolOutcome::text(payload));
    }
    if !vision {
        return fallback_outcome(payload, captured.loot_id, &output.bytes).await;
    }
    Ok(ToolOutcome::with_image(payload, output.mime.to_owned(), &output.bytes))
}

/// 执行一次 `screen_plan`：按 `sessionId` 走真实 RDP 键鼠通道；任一步失败即停。
pub async fn run_plan(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = Args::new(args)
        .optional_u64("sessionId", 1, u64::MAX)?
        .ok_or_else(|| ToolError::invalid("缺少正整数参数 `sessionId`"))?;
    let plan = plan::parse_plan(args)?;
    let total = plan.steps.len();
    let driver = input_driver::RemoteInputDriver::new(core, session_id);
    let report = plan_run::execute(&driver, &plan).await;
    match &report {
        plan_run::PlanReport::Settled { completed } => Ok(ToolOutcome::text(json!({
            "status": "settled", "summary": report.summary(), "completed": completed, "steps": total,
        }))),
        plan_run::PlanReport::Failed { code, failed_step, .. } => Err(ToolError::api(
            code.clone().unwrap_or_else(|| "REMOTE_INPUT_FAILED".to_owned()),
            format!("第 {failed_step} 步失败：{}", report.summary()),
        )),
    }
}

/// 把感知错误映射成工具错误；预算超限要提示模型自己换档或缩小区域。
fn map_perception_error(error: PerceptionError) -> ToolError {
    match error {
        PerceptionError::BudgetRefused { requested_pixels, limit_pixels } => ToolError::api(
            "SCREEN_BUDGET_REFUSED",
            format!(
                "感知预算超限：请求 {requested_pixels}，上限 {limit_pixels}；请换更小的 rung（如 2）或缩小 region 后重试"
            ),
        ),
        PerceptionError::BadRegion => {
            ToolError::invalid("裁剪区域无效：region 必须非零且至少有一部分落在帧内")
        }
        PerceptionError::EmptyFrame => {
            ToolError::api("SCREEN_EMPTY_FRAME", "截图帧为空：解码后的宽高必须非零且像素长度匹配")
        }
        PerceptionError::Encode(message) => {
            ToolError::api("SCREEN_ENCODE_FAILED", format!("感知 JPEG 编码失败：{message}"))
        }
    }
}

/// 把感知覆盖区域转成模型能直接读懂的对象数组。
fn covered_json(covered: &[Rect]) -> Value {
    Value::Array(
        covered
            .iter()
            .map(|rect| {
                json!({ "x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height })
            })
            .collect(),
    )
}

/// 无视觉能力时的降级：JPEG 写入工作区，返回路径而不是图片块。
///
/// 文件写入放进 blocking 线程池，避免在 async 工具路径里同步写大图阻塞 Tokio worker。
async fn fallback_outcome(
    mut payload: Value,
    loot_id: i64,
    bytes: &[u8],
) -> Result<ToolOutcome, ToolError> {
    let directory = workspace::workspace_root().join(FALLBACK_DIR);
    let path = directory.join(format!("screen-{loot_id}-{}.jpg", timestamp_millis()));
    let write_path = path.clone();
    let owned = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
        std::fs::create_dir_all(&directory).map_err(|error| {
            ToolError::api(
                "SCREEN_FALLBACK_WRITE_FAILED",
                format!("创建截图目录 {} 失败：{error}", directory.display()),
            )
        })?;
        std::fs::write(&write_path, owned).map_err(|error| {
            ToolError::api(
                "SCREEN_FALLBACK_WRITE_FAILED",
                format!("写入截图 {} 失败：{error}", write_path.display()),
            )
        })
    })
    .await
    .map_err(|error| {
        ToolError::api("SCREEN_FALLBACK_WRITE_FAILED", format!("截图落盘任务异常中止：{error}"))
    })??;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perception::FrameView;

    /// 纯色 RGBA 帧，测试像素路径用。
    fn solid_frame(width: u16, height: u16) -> FrameView {
        let pixels = usize::from(width) * usize::from(height);
        let mut rgba = Vec::with_capacity(pixels * 4);
        for _ in 0..pixels {
            rgba.extend_from_slice(&[10, 20, 30, 255]);
        }
        FrameView { width, height, rgba }
    }

    /// rung 缺省是 4，0..=4 全部通过；越界或类型不对必须报错。
    #[test]
    fn rung_parse_covers_whole_range() {
        assert_eq!(parse_rung(&json!({})).expect("缺省"), Rung::DirtyCrop);
        for (raw, expected) in [
            (0, Rung::Status),
            (1, Rung::DirtyRects),
            (2, Rung::Downscaled),
            (3, Rung::RegionCrop),
            (4, Rung::DirtyCrop),
        ] {
            assert_eq!(parse_rung(&json!({ "rung": raw })).expect("合法档位"), expected);
        }
        for bad in [json!({ "rung": 5 }), json!({ "rung": -1 }), json!({ "rung": "3" })] {
            assert!(parse_rung(&bad).is_err(), "应拒绝 {bad}");
        }
    }

    /// region：完整对象通过；缺字段 / 零宽 / 字符串 / 超上限都要报错。
    #[test]
    fn region_parse_validates_shape() {
        let parsed = parse_region(&json!({
            "region": { "x": 1, "y": 2, "width": 3, "height": 4 }
        }))
        .expect("完整对象应通过")
        .expect("应返回 Some");
        assert_eq!(parsed, Rect { x: 1, y: 2, width: 3, height: 4 });
        assert!(parse_region(&json!({})).expect("缺省").is_none());

        assert!(
            parse_region(&json!({ "region": { "x": 0, "y": 0, "width": 0, "height": 4 } }))
                .is_err()
        );
        assert!(parse_region(&json!({ "region": { "x": 0, "y": 0, "width": 4 } })).is_err());
        assert!(parse_region(&json!({ "region": "0,0,10,10" })).is_err());
        assert!(
            parse_region(&json!({
                "region": { "x": 0, "y": 0, "width": 16_385, "height": 4 }
            }))
            .is_err()
        );
    }

    /// rung 0/1 只回 JSON，不带任何图片字节。
    #[test]
    fn status_and_dirty_rects_carry_no_bytes() {
        let frame = solid_frame(8, 8);
        for (raw, expected) in [(0, Rung::Status), (1, Rung::DirtyRects)] {
            let rung = parse_rung(&json!({ "rung": raw })).expect("合法档位");
            let request = PerceptionRequest { rung, ..Default::default() };
            let output = perception::perceive(&frame, &[], &request).expect("JSON 档位不应失败");
            assert_eq!(output.rung, expected);
            assert_eq!(output.mime, "application/json");
            assert!(output.bytes.is_empty());
        }
    }

    /// rung 3 的输出宽高必须等于 region 裁剪尺寸。
    #[test]
    fn region_crop_matches_requested_size() {
        let frame = solid_frame(16, 16);
        let region = parse_region(&json!({
            "region": { "x": 2, "y": 3, "width": 5, "height": 4 }
        }))
        .expect("合法 region");
        let request = PerceptionRequest { rung: Rung::RegionCrop, scale: 1.0, region };
        let output = perception::perceive(&frame, &[], &request).expect("裁剪应成功");
        assert_eq!((output.width, output.height), (5, 4));
        assert_eq!(output.covered, vec![Rect { x: 2, y: 3, width: 5, height: 4 }]);
    }

    /// rung 4 在没有脏矩形时按既定行为退回整帧。
    #[test]
    fn dirty_crop_without_dirty_falls_back_to_full_frame() {
        let frame = solid_frame(9, 7);
        let output = perception::perceive(&frame, &[], &PerceptionRequest::default())
            .expect("空脏矩形应退回整帧");
        assert_eq!(output.rung, Rung::DirtyCrop);
        assert_eq!((output.width, output.height), (9, 7));
        assert_eq!(output.covered, vec![Rect { x: 0, y: 0, width: 9, height: 7 }]);
    }

    /// 无视觉能力时截图必须落盘，并返回路径而不是图片块。
    #[tokio::test]
    async fn fallback_writes_file_and_returns_path() {
        let payload = json!({ "agent": "abc123", "loot_id": "L1" });
        let outcome = fallback_outcome(payload, 1, &[0xFF, 0xD8, 0xFF]).await.expect("应成功落盘");
        assert_eq!(outcome.content.len(), 1, "降级路径不应返回图片块");

        let path = outcome.structured["path"].as_str().expect("payload 必须带 path");
        let written = std::fs::read(path).expect("截图文件必须存在");
        assert_eq!(written, vec![0xFF, 0xD8, 0xFF]);
        assert_eq!(outcome.structured["transport"], json!("file"));
        assert_eq!(outcome.structured["hint"], json!(VISION_UNAVAILABLE_HINT));

        let _ = std::fs::remove_file(path);
    }
}
