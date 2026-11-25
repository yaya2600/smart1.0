//! RDP 图形桌面工具：开会话、取帧、键鼠输入。
//!
//! 单独成文件的原因与 `app/src/core/dispatch/remote_rdp.rs` 一致：`remote.rs`
//! 已到单文件行数上限，新工具一律另起小文件；参数归一化与结果裁剪在这里，
//! 真正的建连 / 取帧 / 投递在 app 派发层，GUI 与 AI 共用同一段业务。
//!
//! 三条工具的闭环是：`remote_rdp_open` → `remote_rdp_frame` 看画面 →
//! `remote_rdp_input` 操作 → 再取一帧复核。取帧用 peek 语义，不吃掉前端
//! 轮询要拿的那一帧，所以 AI 与 GUI 可以同时看同一个会话。

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::remote::{
    ARG_CREDENTIAL_REF, ARG_HOST, ARG_ID, ARG_PASSWORD, ARG_PORT, ARG_SESSION_ID, ARG_TARGET_ID,
    ARG_USERNAME, FIELD_SESSION_ID, MAX_PORT, MIN_PORT, SOURCE_ADHOC, SOURCE_TARGET,
    optional_raw_string, optional_target_id, required_session_id, with_source,
};
use super::runtime::{CoreCommand, CoreDispatch};

/// 参数名：RDP 桌面宽度（像素）。
const ARG_WIDTH: &str = "width";
/// 参数名：RDP 桌面高度（像素）。
const ARG_HEIGHT: &str = "height";
/// 参数名：AD 账号的登录域；本机账号留空。
const ARG_DOMAIN: &str = "domain";
/// 参数名：JPEG 编码质量，30..=95，缺省 75。
const ARG_QUALITY: &str = "quality";
/// 参数名：键鼠事件数组，按顺序执行。
const ARG_EVENTS: &str = "events";

/// 会话命令名：打开 RDP 会话。
const COMMAND_RDP_OPEN: &str = "remote.rdp_open";
/// 会话命令名：取最新一帧（peek）。
const COMMAND_RDP_FRAME: &str = "remote.rdp_frame";
/// 会话命令名：批量投递键鼠事件。
const COMMAND_RDP_INPUT: &str = "remote.rdp_input";

/// 桌面尺寸下界：0 让远端建不出桌面。
const MIN_DIMENSION: u64 = 1;
/// 桌面尺寸上界：与 GUI 命令层、派发层共用 4096 单边上限。
const MAX_DIMENSION: u64 = 4096;
/// 未指定宽度时的默认值，与 GUI 命令层口径一致。
const DEFAULT_WIDTH: u64 = 1280;
/// 未指定高度时的默认值，与 GUI 命令层口径一致。
const DEFAULT_HEIGHT: u64 = 720;

/// 打开一条 RDP 桌面会话，返回 `sessionId`。
///
/// 两种入参二选一：`targetId`（兼容别名 `id`）复用已保存目标；或内联
/// `host` + `username` + `password`/`credentialRef`。口令优先级由派发层
/// 统一裁决（内联 `password` > `credentialRef` > 目标自带），工具层原样透传。
pub async fn run_open(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let target_id = optional_target_id(args)?;
    let host = reader.optional_str(ARG_HOST)?;
    let port = reader.optional_u64(ARG_PORT, MIN_PORT, MAX_PORT)?;
    let username = reader.optional_str(ARG_USERNAME)?;
    let domain = reader.optional_str(ARG_DOMAIN)?;
    let width =
        reader.optional_u64(ARG_WIDTH, MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_WIDTH);
    let height =
        reader.optional_u64(ARG_HEIGHT, MIN_DIMENSION, MAX_DIMENSION)?.unwrap_or(DEFAULT_HEIGHT);
    let password = optional_raw_string(args, ARG_PASSWORD)?;
    let credential_ref = reader.optional_str(ARG_CREDENTIAL_REF)?;

    // 与 `remote_ssh_open` 同一套口径：缺参时一次把两种合法形态讲清，
    // 模型下一轮就能改对，而不是逐个字段试错。
    if target_id.is_none() {
        let usage = format!(
            "合法形态二选一：① 已保存目标 {{\"{ARG_TARGET_ID}\": 7}}（兼容别名 \"{ARG_ID}\"）；\
             ② 内联连接 {{\"{ARG_HOST}\": \"10.0.0.5\", \"{ARG_USERNAME}\": \"Administrator\", \
             \"{ARG_PASSWORD}\": \"...\"}}（口令也可换成 \"{ARG_CREDENTIAL_REF}\" 引用保险箱）"
        );
        if host.is_none() {
            return Err(ToolError::invalid(format!(
                "缺少 `{ARG_TARGET_ID}`，也没有内联的 `{ARG_HOST}`。{usage}"
            )));
        }
        if username.is_none() {
            return Err(ToolError::invalid(format!("内联连接必须提供 `{ARG_USERNAME}`。{usage}")));
        }
        if password.is_none() && credential_ref.is_none() {
            return Err(ToolError::invalid(format!(
                "内联连接必须提供 `{ARG_PASSWORD}` 或 `{ARG_CREDENTIAL_REF}`。{usage}"
            )));
        }
    }

    let mut params = serde_json::Map::new();
    if let Some(id) = target_id {
        params.insert(ARG_TARGET_ID.to_owned(), json!(id));
    }
    if let Some(host) = host {
        params.insert(ARG_HOST.to_owned(), json!(host));
    }
    if let Some(port) = port {
        params.insert(ARG_PORT.to_owned(), json!(port));
    }
    if let Some(username) = username {
        params.insert(ARG_USERNAME.to_owned(), json!(username));
    }
    if let Some(domain) = domain {
        params.insert(ARG_DOMAIN.to_owned(), json!(domain));
    }
    params.insert(ARG_WIDTH.to_owned(), json!(width));
    params.insert(ARG_HEIGHT.to_owned(), json!(height));
    if let Some(secret) = password {
        params.insert(ARG_PASSWORD.to_owned(), json!(secret));
    }
    if let Some(reference) = credential_ref {
        params.insert(ARG_CREDENTIAL_REF.to_owned(), json!(reference));
    }

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_RDP_OPEN.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    let session_id = data.get(FIELD_SESSION_ID).cloned().unwrap_or(Value::Null);
    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_RDP_OPEN,
        session_id = %session_id,
        width,
        height,
        "打开 RDP 会话"
    );
    let source = if target_id.is_some() { SOURCE_TARGET } else { SOURCE_ADHOC };
    Ok(ToolOutcome::text(with_source(data, source, &[(FIELD_SESSION_ID, session_id)])))
}

/// 取 RDP 会话的最新一帧；`vision` 为 `false` 时只回 JSON 元数据。
///
/// 派发层用 `peek_frame`，只读当前画面，不消费 GUI 的取帧游标。还没收到
/// 首帧时原样透出 `RDP_FRAME_PENDING`——那是瞬态，调用方稍后重试即可，
/// 不要把步骤判死。图片体积已经过 JPEG 压缩，这里不再做二次裁剪。
pub async fn run_frame(
    core: &dyn CoreDispatch,
    args: &Value,
    vision: bool,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let quality = reader
        .optional_u64(
            ARG_QUALITY,
            u64::from(crate::image_encode::MIN_JPEG_QUALITY),
            u64::from(crate::image_encode::MAX_JPEG_QUALITY),
        )?
        .unwrap_or(u64::from(crate::image_encode::DEFAULT_JPEG_QUALITY));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_RDP_FRAME.to_owned(),
            params: json!({ ARG_SESSION_ID: session_id, ARG_QUALITY: quality }),
        })
        .await?;

    let mime = data.get("mime").and_then(Value::as_str).unwrap_or("image/jpeg").to_owned();
    let encoded = data.get("base64").and_then(Value::as_str).ok_or_else(|| {
        ToolError::api("RDP_FRAME_INVALID", "派发层没有返回 base64 画面，无法交给模型")
    })?;
    let bytes = BASE64.decode(encoded).map_err(|error| {
        ToolError::api("RDP_FRAME_INVALID", format!("画面 base64 解码失败：{error}"))
    })?;

    // 元数据在两档里都要带上：模型即使看不见图，也能靠 sequence 判断画面有没有推进。
    let mut meta = serde_json::Map::new();
    meta.insert("mime".to_owned(), json!(mime));
    meta.insert("width".to_owned(), data.get("width").cloned().unwrap_or(Value::Null));
    meta.insert("height".to_owned(), data.get("height").cloned().unwrap_or(Value::Null));
    meta.insert("sequence".to_owned(), data.get("sequence").cloned().unwrap_or(Value::Null));
    meta.insert("sizeBytes".to_owned(), json!(bytes.len()));
    meta.insert(FIELD_SESSION_ID.to_owned(), json!(session_id));

    tracing::debug!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_RDP_FRAME,
        session_id,
        quality,
        bytes = bytes.len(),
        vision,
        "取 RDP 画面"
    );

    if vision {
        meta.insert(
            "hint".to_owned(),
            json!("这是最新一帧；操作后用 remote_rdp_input，再取一帧复核画面变化"),
        );
        Ok(ToolOutcome::with_image(Value::Object(meta), mime, &bytes))
    } else {
        // 无视觉能力时不能把 base64 塞回文本：那既浪费上下文，模型也读不出像素。
        meta.insert(
            "hint".to_owned(),
            json!("当前模型不支持视觉输入，未内联图片；可在界面屏幕页查看，或继续 remote_rdp_input 后用 sequence 变化判断画面是否推进"),
        );
        Ok(ToolOutcome::text(Value::Object(meta)))
    }
}

/// 向 RDP 会话批量投递键鼠事件。
///
/// 工具层只校验「非空数组」，事件字段的严格反序列化在派发层完成：
/// 字段漂移在入口就报错，不会把半截点击发到远端桌面。
pub async fn run_input(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let events = match args.get(ARG_EVENTS) {
        Some(Value::Array(items)) if !items.is_empty() => Value::Array(items.clone()),
        Some(Value::Array(_)) => {
            return Err(ToolError::invalid(format!("`{ARG_EVENTS}` 不能为空数组")));
        }
        Some(_) => {
            return Err(ToolError::invalid(format!(
                "参数 `{ARG_EVENTS}` 必须是事件对象数组，例如 [{{\"kind\":\"mouseMove\",\"x\":100,\"y\":200}}]"
            )));
        }
        None => return Err(ToolError::invalid(format!("缺少数组参数 `{ARG_EVENTS}`"))),
    };

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_RDP_INPUT.to_owned(),
            params: json!({ ARG_SESSION_ID: session_id, ARG_EVENTS: events }),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_RDP_INPUT,
        session_id,
        "投递 RDP 键鼠事件"
    );
    let mut fields = vec![(FIELD_SESSION_ID, json!(session_id))];
    if let Some(sent) = data.get("sent") {
        fields.push(("sent", sent.clone()));
    }
    Ok(ToolOutcome::text(with_source(data, SOURCE_ADHOC, &fields)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;
    use crate::ai::types::ToolContent;

    /// 脚本化核心替身：固定回放一条应答并记录收到的命令，不碰数据库、不发网络请求。
    struct ScriptedCore {
        /// 固定应答；`Err` 用于验证错误码原样透传。
        reply: Result<Value, ToolError>,
        /// 按调用顺序记录的命令。
        seen: Mutex<Vec<CoreCommand>>,
    }

    impl ScriptedCore {
        /// 构造一个固定应答的替身。
        fn new(reply: Result<Value, ToolError>) -> Self {
            Self { reply, seen: Mutex::new(Vec::new()) }
        }

        /// 取走已记录的命令，供断言使用。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }
    }

    impl CoreDispatch for ScriptedCore {
        fn dispatch<'a>(
            &'a self,
            command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            self.seen.lock().expect("命令记录锁未中毒").push(command);
            let reply = self.reply.clone();
            Box::pin(async move { reply })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async { Err(ToolError::not_found("RDP 工具不读 loot")) })
        }
    }

    /// 已保存目标形态：下发的参数里只带 targetId，来源标 target。
    #[tokio::test]
    async fn open_target_id_dispatches_target_source() {
        let core = ScriptedCore::new(Ok(json!({ "sessionId": 9 })));

        let outcome = run_open(&core, &json!({ "targetId": 4 })).await.expect("打开成功");

        assert_eq!(outcome.structured["sessionId"], 9);
        assert_eq!(outcome.structured["source"], "target");
        match core.take_seen().as_slice() {
            [CoreCommand::SessionCommand { command, params }] => {
                assert_eq!(command, COMMAND_RDP_OPEN);
                assert_eq!(params["targetId"], 4);
                assert_eq!(params["width"], 1280);
                assert_eq!(params["height"], 720);
            }
            other => panic!("命令不符：{other:?}"),
        }
    }

    /// 内联形态：host/username/password 原样下发，来源标 adhoc。
    #[tokio::test]
    async fn open_inline_marks_adhoc() {
        let core = ScriptedCore::new(Ok(json!({ "sessionId": 3 })));

        let outcome = run_open(
            &core,
            &json!({ "host": "10.0.0.5", "username": "Administrator", "password": "p a s s" }),
        )
        .await
        .expect("打开成功");

        assert_eq!(outcome.structured["source"], "adhoc");
        match core.take_seen().as_slice() {
            [CoreCommand::SessionCommand { params, .. }] => {
                assert_eq!(params["host"], "10.0.0.5");
                assert_eq!(params["username"], "Administrator");
                // 口令不 trim：首尾空格可能是语义的一部分。
                assert_eq!(params["password"], "p a s s");
            }
            other => panic!("命令不符：{other:?}"),
        }
    }

    /// 两种形态都缺时给出用法，而不是让派发层报一个含糊的错。
    #[tokio::test]
    async fn open_without_target_or_host_reports_usage() {
        let core = ScriptedCore::new(Ok(json!({ "sessionId": 1 })));

        let error = run_open(&core, &json!({})).await.expect_err("应报参数错误");

        assert!(error.message.contains("合法形态二选一"), "实际：{}", error.message);
        assert!(core.take_seen().is_empty());
    }

    /// 有视觉能力：文本 + 图片两块，图片内容与派发层给的字节一致。
    #[tokio::test]
    async fn frame_returns_image_when_vision_enabled() {
        let image = b"fake-jpeg-bytes";
        let core = ScriptedCore::new(Ok(json!({
            "mime": "image/jpeg",
            "base64": BASE64.encode(image),
            "width": 1280,
            "height": 720,
            "sequence": 42,
        })));

        let outcome = run_frame(&core, &json!({ "sessionId": 5 }), true).await.expect("取帧成功");

        assert_eq!(outcome.content.len(), 2);
        match &outcome.content[1] {
            ToolContent::Image { mime_type, data } => {
                assert_eq!(mime_type, "image/jpeg");
                assert_eq!(data, &BASE64.encode(image));
            }
            other => panic!("第二块不是图片：{other:?}"),
        }
        assert_eq!(outcome.structured["sequence"], 42);
        assert_eq!(outcome.structured["sizeBytes"], image.len());
        match core.take_seen().as_slice() {
            [CoreCommand::SessionCommand { command, params }] => {
                assert_eq!(command, COMMAND_RDP_FRAME);
                assert_eq!(params["sessionId"], 5);
                assert_eq!(params["quality"], 75);
            }
            other => panic!("命令不符：{other:?}"),
        }
    }

    /// 无视觉能力：只回 JSON，不内联巨型 base64，并且带上可选提示。
    #[tokio::test]
    async fn frame_without_vision_returns_json_only() {
        let core = ScriptedCore::new(Ok(json!({
            "mime": "image/jpeg",
            "base64": BASE64.encode(b"jpeg"),
            "width": 800,
            "height": 600,
            "sequence": 7,
        })));

        let outcome = run_frame(&core, &json!({ "sessionId": 2, "quality": 50 }), false)
            .await
            .expect("取帧成功");

        assert_eq!(outcome.content.len(), 1);
        assert!(outcome.structured.get("base64").is_none());
        assert_eq!(outcome.structured["width"], 800);
        assert_eq!(outcome.structured["sequence"], 7);
        assert!(
            outcome.structured["hint"].as_str().is_some_and(|text| text.contains("不支持视觉"))
        );
    }

    /// 首帧未到：`RDP_FRAME_PENDING` 原样透传，工具层不改写成别的码。
    #[tokio::test]
    async fn frame_propagates_pending_code() {
        let core = ScriptedCore::new(Err(ToolError::api(
            crate::remote::RDP_FRAME_PENDING,
            "还没有收到第一帧",
        )));

        let error = run_frame(&core, &json!({ "sessionId": 3 }), true).await.expect_err("应透传");

        assert_eq!(error.code, crate::remote::RDP_FRAME_PENDING);
    }

    /// 空数组在工具层就拒绝，不下发一条注定失败的点击。
    #[tokio::test]
    async fn input_rejects_empty_events() {
        let core = ScriptedCore::new(Ok(json!({ "sent": 0 })));

        let error = run_input(&core, &json!({ "sessionId": 1, "events": [] }))
            .await
            .expect_err("应报参数错误");

        assert!(error.message.contains("不能为空数组"), "实际：{}", error.message);
        assert!(core.take_seen().is_empty());
    }

    /// 正常事件数组原样下发，事件形状由派发层做严格反序列化。
    #[tokio::test]
    async fn input_dispatches_events_in_order() {
        let core = ScriptedCore::new(Ok(json!({ "sessionId": 6, "sent": 2 })));
        let events = json!([
            { "kind": "mouseMove", "x": 10, "y": 20 },
            { "kind": "mouseButton", "button": "left", "pressed": true, "x": 10, "y": 20 }
        ]);

        let outcome =
            run_input(&core, &json!({ "sessionId": 6, "events": events })).await.expect("投递成功");

        assert_eq!(outcome.structured["sent"], 2);
        match core.take_seen().as_slice() {
            [CoreCommand::SessionCommand { command, params }] => {
                assert_eq!(command, COMMAND_RDP_INPUT);
                assert_eq!(params["events"].as_array().map(Vec::len), Some(2));
                assert_eq!(params["events"][1]["kind"], "mouseButton");
            }
            other => panic!("命令不符：{other:?}"),
        }
    }
}
