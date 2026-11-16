//! loot 域命令：抓取结果（截图 / 文件 / 凭据）的列表、取图与落盘。
//!
//! 前端契约来自 `master/src/lib/commands.ts`：
//! - `loot_list` 对应旧 REST 的 `GET /loot`（分页 + 类型 / agent 过滤）；
//! - `loot_get_base64` 对应 `GET /loot/{id}`，返回 base64 文本给 WebView 预览；
//! - `loot_save_to_download` 在进程内解信封并落盘，只把绝对路径交给前端。
//!
//! 本层不直接读数据库：三条命令全部折成会话命令交给 `CoreDispatch`，
//! 过滤语义（子串匹配、分页 clamp、十六进制 agent id 解析）留在 app / core。
//! 这样截图页与 AI 工具看到的是一份规则，不会出现「页面查到的和工具查到的不一样」。

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};
use smartlink_app::Core;
use tauri::{AppHandle, State};

use crate::fs_util::{resolve_download_dir, save_bytes_to_dir};

use super::{dispatcher, session_command, to_command_error};

/// 会话命令名：分页列出 loot。
const SESSION_LOOT_LIST: &str = "loot.list";
/// 会话命令名：读取单条 loot 正文（base64 信封）。
pub(super) const SESSION_LOOT_SHOW: &str = "loot.show";

/// 信封印记；上游改了编码方式时必须显式报错，不能把非 base64 当 base64 解。
const ENCODING_BASE64: &str = "base64";

/// 读取失败的错误码：信封结构不对、编码不符或内容为空。
const ERROR_LOOT_READ_FAILED: &str = "LOOT_READ_FAILED";
/// 落盘失败的错误码：解码、目录解析或写文件失败。
const ERROR_LOOT_DOWNLOAD_FAILED: &str = "LOOT_DOWNLOAD_FAILED";

/// 前端没给文件名时的兜底名。
///
/// 截图多为 BMP / PNG，但扩展名由服务端文件名决定；兜底值只在调用方
/// 明确不提供名字时使用，`fs_util` 还会再做一次清洗与同名去重。
const DEFAULT_SAVE_NAME: &str = "screenshot.bin";

/// 分页列出 loot。
///
/// `kind` / `agent_id` 是可选过滤：空白串一律当作「不过滤」丢弃，否则
/// dispatch 侧会把空串当成有效条件，把结果收窄成全空。
/// `limit` / `offset` 缺省不落键，由 core 用默认页大小与 0 偏移。
#[tauri::command]
pub async fn loot_list(
    state: State<'_, Arc<Core>>,
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Value, String> {
    let params = list_params(kind, agent_id, limit, offset);
    let dispatch = dispatcher(state.inner());
    dispatch.dispatch(session_command(SESSION_LOOT_LIST, params)).await.map_err(to_command_error)
}

/// 读取单条 loot 的 base64 正文。
///
/// 返回纯 base64 字符串而不是整个信封：前端只做 `atob` + `Blob`，
/// 多传一层 `{ encoding, data }` 只会让调用方多写一次解包。
#[tauri::command]
pub async fn loot_get_base64(state: State<'_, Arc<Core>>, id: i64) -> Result<String, String> {
    let dispatch = dispatcher(state.inner());
    let envelope = dispatch
        .dispatch(session_command(SESSION_LOOT_SHOW, id_params(id)))
        .await
        .map_err(to_command_error)?;
    let data = read_base64(&envelope, ERROR_LOOT_READ_FAILED, &format!("loot {id}"))?;
    if data.is_empty() {
        return Err(format!("{ERROR_LOOT_READ_FAILED}: loot {id} 内容为空"));
    }
    Ok(data)
}

/// 把单条 loot 落盘到系统下载目录，返回最终绝对路径。
///
/// 目录由 Rust 侧固定解析，前端只能影响文件名；文件名还要经过
/// `fs_util` 的非法字符清洗，避免 `../x` 这类输入穿出下载目录。
#[tauri::command]
pub async fn loot_save_to_download(
    app: AppHandle,
    state: State<'_, Arc<Core>>,
    id: i64,
    filename: Option<String>,
) -> Result<String, String> {
    let dispatch = dispatcher(state.inner());
    let envelope = dispatch
        .dispatch(session_command(SESSION_LOOT_SHOW, id_params(id)))
        .await
        .map_err(to_command_error)?;
    let encoded = read_base64(&envelope, ERROR_LOOT_DOWNLOAD_FAILED, &format!("loot {id}"))?;
    let bytes = BASE64.decode(encoded.as_str()).map_err(|error| {
        format!("{ERROR_LOOT_DOWNLOAD_FAILED}: loot {id} base64 解码失败：{error}")
    })?;
    if bytes.is_empty() {
        return Err(format!("{ERROR_LOOT_DOWNLOAD_FAILED}: loot {id} 内容为空"));
    }

    let dir = resolve_download_dir(&app)?;
    let name = resolve_save_name(filename);
    let target = save_bytes_to_dir(&dir, &name, &bytes)?;
    tracing::info!(
        loot_id = id,
        size_bytes = bytes.len(),
        path = %target.display(),
        "loot 已保存到本地"
    );
    Ok(target.display().to_string())
}

/// 折出 `loot.list` 的参数对象。
///
/// 文本过滤先 trim：空白串视为未指定，不落键。判断放在命令层是因为
/// dispatch 的 `param_opt_str` 只认 `as_str`，空串会被照单全收。
pub(super) fn list_params(
    kind: Option<String>,
    agent_id: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Map<String, Value> {
    let mut params = Map::new();
    if let Some(kind) = trim_filter(kind) {
        params.insert("kind".to_owned(), Value::String(kind));
    }
    if let Some(agent_id) = trim_filter(agent_id) {
        params.insert("agent_id".to_owned(), Value::String(agent_id));
    }
    if let Some(limit) = limit {
        params.insert("limit".to_owned(), Value::from(limit));
    }
    if let Some(offset) = offset {
        params.insert("offset".to_owned(), Value::from(offset));
    }
    params
}

/// 折出 `id` 参数：用 JSON 数字传递，dispatch 同时接受数字与数字字符串，
/// 这里选更严格的一侧，避免命令层放宽后前端悄悄传错类型。
pub(super) fn id_params(id: i64) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("id".to_owned(), Value::from(id));
    params
}

/// 过滤串归一：trim 后为空返回 `None`，否则返回去掉首尾空白的值。
fn trim_filter(value: Option<String>) -> Option<String> {
    value.map(|raw| raw.trim().to_owned()).filter(|trimmed| !trimmed.is_empty())
}

/// 从 base64 信封里取正文；编码不符或字段缺失时按给定错误码报错。
///
/// `label` 只用于错误文案（例如 `loot 42`），不参与判定。
pub(super) fn read_base64(
    envelope: &Value,
    error_code: &str,
    label: &str,
) -> Result<String, String> {
    let encoding = envelope.get("encoding").and_then(Value::as_str);
    if encoding != Some(ENCODING_BASE64) {
        return Err(format!(
            "{error_code}: {label} 信封编码不是 {ENCODING_BASE64}（收到 {encoding:?}）"
        ));
    }
    envelope
        .get("data")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("{error_code}: {label} 信封缺少 data 字段"))
}

/// 前端没给名字或只给空白时回落固定名，避免用空字符串做落盘名。
pub(super) fn resolve_save_name(name: Option<String>) -> String {
    name.map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or_else(|| DEFAULT_SAVE_NAME.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缺省的可选参数不能落键：core 会用默认页大小与 0 偏移。
    #[test]
    fn list_params_skip_absent_optionals() {
        let params = list_params(None, None, None, None);
        assert!(params.is_empty());
    }

    /// 空白过滤串必须当成未指定，否则空串会作为 LIKE 条件把结果收窄成全空。
    #[test]
    fn list_params_drop_blank_filters() {
        let params = list_params(Some("  ".to_owned()), Some("\t".to_owned()), None, None);
        assert!(!params.contains_key("kind"));
        assert!(!params.contains_key("agent_id"));

        let params =
            list_params(Some(" screenshot ".to_owned()), Some("DEADBEEF".to_owned()), None, None);
        assert_eq!(params.get("kind").and_then(Value::as_str), Some("screenshot"));
        // dispatch 侧读 snake_case；camelCase 键名会静默失效。
        assert_eq!(params.get("agent_id").and_then(Value::as_str), Some("DEADBEEF"));
        assert!(!params.contains_key("agentId"));
    }

    /// 分页参数以 JSON 数字落键，不接受字符串。
    #[test]
    fn list_params_keep_paging_as_numbers() {
        let params = list_params(None, None, Some(1), Some(0));
        assert_eq!(params.get("limit").and_then(Value::as_u64), Some(1));
        assert_eq!(params.get("offset").and_then(Value::as_u64), Some(0));
    }

    /// id 走数字类型：数据库主键是 64 位整数，不能被截断成 32 位。
    #[test]
    fn id_params_keep_i64() {
        let params = id_params(4_294_967_296);
        assert_eq!(params.get("id").and_then(Value::as_i64), Some(4_294_967_296));
        assert_eq!(params.len(), 1);
    }

    /// 编码标记不符或缺少 data 时必须报错，不能把空串当成功。
    #[test]
    fn read_base64_rejects_bad_envelopes() {
        let wrong_encoding = serde_json::json!({ "encoding": "raw", "data": "AAAA" });
        assert!(read_base64(&wrong_encoding, ERROR_LOOT_READ_FAILED, "loot 1").is_err());

        let missing_data = serde_json::json!({ "encoding": ENCODING_BASE64 });
        assert!(read_base64(&missing_data, ERROR_LOOT_READ_FAILED, "loot 1").is_err());

        let ok = serde_json::json!({ "encoding": ENCODING_BASE64, "data": "QkM=" });
        assert_eq!(read_base64(&ok, ERROR_LOOT_READ_FAILED, "loot 1").expect("应成功"), "QkM=");
    }

    /// 文件名缺省、空白与两侧空白三种输入都要得到可用的落盘名。
    #[test]
    fn resolve_save_name_falls_back() {
        assert_eq!(resolve_save_name(None), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some("   ".to_owned())), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some(" shot.bmp ".to_owned())), "shot.bmp");
    }
}
