//! 屏幕帧拉取端点（P4）：master 按需拉取「最新一帧」，不再有 WebSocket 推流。
//!
//! 单机单用户架构下屏幕流是「快照槽 + 拉取」模型：`FrameSink` 只保留每个
//! agent 的最新完整帧，HTTP 端点把这一帧交给本机 master。这样做的理由：
//! - 没有订阅者时不做广播与唤醒，空闲开销为零；
//! - 消费端慢只会看到旧帧，不会积压延迟；
//! - 二进制帧走 `application/octet-stream`，不经过 base64 与 JSON 序列化。
//!
//! 帧体格式与旧 WS 通道保持一致：`[1 字节 flags][H.264 Annex-B 负载]`，
//! flags 的 bit0 为 1 表示关键帧。master 前端解码器据此判断是否重建解码器。
//!
//! 端点：
//! - `GET  /api/v1/screen/{id}/meta`     → 流参数 + 快照槽统计
//! - `GET  /api/v1/screen/{id}/frame`    → 最新帧二进制；尚无帧时 204
//! - `POST /api/v1/screen/{id}/keyframe` → 请求编码器尽快产出一个关键帧

use axum::Json;
use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tracing::info;
use utoipa::ToSchema;

use crate::frame_sink::FrameSink;

use super::agents::AgentApiError;
use super::parse_api_agent_id;

/// 屏幕流编码格式名。当前固定 H.264，前端据此选择 WebCodecs 解码器。
const SCREEN_CODEC_H264: &str = "h264";

/// 码流封装格式：Annex-B（带 00 00 00 01 起始码），与 Demon 侧编码器一致。
const SCREEN_FORMAT_ANNEXB: &str = "annexb";

/// 每帧二进制前缀的字节数：1 字节 flags + 紧随其后的 Annex-B 负载。
const SCREEN_FRAME_PREFIX_BYTES: u8 = 1;

/// flags 字节中表示关键帧（IDR）的位掩码，对应 `ScreenFrameFlags::KEYFRAME`。
const SCREEN_FRAME_KEYFRAME_FLAG: u8 = 0b0000_0001;

/// 帧响应体的 Content-Type：纯二进制，避免任何文本编码转换。
const SCREEN_FRAME_CONTENT_TYPE: &str = "application/octet-stream";

/// 诊断头：本帧的帧序号（十进制字符串）。master 不需要它也能解码，
/// 保留是为了在抓包与日志里对齐「哪一帧丢了」。
const SCREEN_FRAME_SEQ_HEADER: &str = "x-screen-frame-seq";

/// 诊断头：采集时刻（微秒，QPC 相对基准，不是墙钟）。
const SCREEN_FRAME_CAPTURE_TS_HEADER: &str = "x-screen-capture-ts-us";

/// 屏幕流参数与快照槽状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct ScreenMetaResponse {
    /// 码流编码格式，固定 `h264`。
    pub codec: String,
    /// 码流封装格式，固定 `annexb`。
    pub format: String,
    /// 每帧前缀字节数，前端据此剥离 flags 后把剩余字节交给解码器。
    pub frame_prefix_bytes: u8,
    /// flags 中关键帧位的掩码。
    pub keyframe_flag: u8,
    /// 快照槽里是否已有至少一帧完整画面。
    pub has_frame: bool,
    /// 快照槽累计统计。
    pub stats: ScreenStatsBody,
}

/// 快照槽累计统计（从 `FrameSinkStats` 映射而来）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct ScreenStatsBody {
    /// 收到的 2590 回调帧数（含分片）。
    pub received_frames: u64,
    /// 成功重组并写入快照槽的完整帧数。
    pub stored_frames: u64,
    /// 帧头解析失败或分片重组失败的次数。
    pub malformed_frames: u64,
}

/// 关键帧请求体。字段可省略：前端只想尽快恢复画面时不带原因。
#[derive(Debug, Default, Deserialize, ToSchema)]
pub(super) struct KeyframeRequestBody {
    /// 请求原因（如 `render-freeze`、`idr`），只写日志，不参与控制逻辑。
    #[serde(default)]
    pub reason: Option<String>,
}

/// 关键帧请求的响应体。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct KeyframeRequestResponse {
    /// 请求已登记；编码器在下一个采集周期处理。
    pub requested: bool,
}

#[utoipa::path(
    get,
    path = "/screen/{id}/meta",
    context_path = "/api/v1",
    tag = "screen",
    params(("id" = String, Path, description = "Agent id（十六进制）")),
    responses(
        (status = 200, description = "屏幕流参数与快照槽统计", body = ScreenMetaResponse),
        (status = 400, description = "Agent id 非法", body = super::errors::ApiErrorBody)
    )
)]
pub(super) async fn get_screen_meta(
    Path(id): Path<String>,
) -> Result<Json<ScreenMetaResponse>, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    let sink = FrameSink::global();
    let stats = sink.stats(agent_id);

    Ok(Json(ScreenMetaResponse {
        codec: SCREEN_CODEC_H264.to_owned(),
        format: SCREEN_FORMAT_ANNEXB.to_owned(),
        frame_prefix_bytes: SCREEN_FRAME_PREFIX_BYTES,
        keyframe_flag: SCREEN_FRAME_KEYFRAME_FLAG,
        has_frame: sink.latest(agent_id).is_some(),
        stats: ScreenStatsBody {
            received_frames: stats.received_frames,
            stored_frames: stats.stored_frames,
            malformed_frames: stats.malformed_frames,
        },
    }))
}

#[utoipa::path(
    get,
    path = "/screen/{id}/frame",
    context_path = "/api/v1",
    tag = "screen",
    params(("id" = String, Path, description = "Agent id（十六进制）")),
    responses(
        (status = 200, description = "[1 字节 flags][Annex-B 负载]", body = Vec<u8>),
        (status = 204, description = "还没有完整帧"),
        (status = 400, description = "Agent id 非法", body = super::errors::ApiErrorBody)
    )
)]
pub(super) async fn get_screen_frame(Path(id): Path<String>) -> Result<Response, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;

    // 取的是 Arc 快照：与回调线程共享同一份负载，不复制 H.264 数据。
    let Some(frame) = FrameSink::global().latest(agent_id) else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };

    // 旧 WS 通道的线上格式：1 字节 flags + Annex-B；前端解码逻辑零改动。
    let mut body = Vec::with_capacity(usize::from(SCREEN_FRAME_PREFIX_BYTES) + frame.payload.len());
    body.push(frame.flags.bits());
    body.extend_from_slice(&frame.payload);

    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(SCREEN_FRAME_CONTENT_TYPE));
    insert_numeric_header(headers, SCREEN_FRAME_SEQ_HEADER, u64::from(frame.frame_seq));
    insert_numeric_header(headers, SCREEN_FRAME_CAPTURE_TS_HEADER, frame.capture_ts_us);

    Ok(response)
}

#[utoipa::path(
    post,
    path = "/screen/{id}/keyframe",
    context_path = "/api/v1",
    tag = "screen",
    params(("id" = String, Path, description = "Agent id（十六进制）")),
    request_body = KeyframeRequestBody,
    responses(
        (status = 200, description = "关键帧请求已登记", body = KeyframeRequestResponse),
        (status = 400, description = "Agent id 非法", body = super::errors::ApiErrorBody)
    )
)]
pub(super) async fn request_screen_keyframe(
    Path(id): Path<String>,
    body: Option<Json<KeyframeRequestBody>>,
) -> Result<Json<KeyframeRequestResponse>, AgentApiError> {
    let agent_id = parse_api_agent_id(&id)?;
    let reason = body.and_then(|Json(body)| body.reason);

    FrameSink::global().request_keyframe(agent_id);
    info!(
        agent_id = format_args!("{agent_id:08X}"),
        reason = reason.as_deref().unwrap_or("unspecified"),
        "screen keyframe requested via rest"
    );

    Ok(Json(KeyframeRequestResponse { requested: true }))
}

/// 写入十进制数字头。值不可能是非法字符，失败只可能是头部超长，
/// 此时静默跳过诊断头——不能因为诊断信息让整帧失败。
fn insert_numeric_header(headers: &mut HeaderMap, name: &'static str, value: u64) {
    if let Ok(parsed) = HeaderValue::from_str(&value.to_string()) {
        headers.insert(name, parsed);
    }
}
