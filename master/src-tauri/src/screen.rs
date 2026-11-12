//! 屏幕帧拉取命令（P4）：前端按节拍拉取 agent 的「最新一帧」，不再走 WebSocket。
//!
//! 为什么改拉取式：单机单用户下没有多订阅者，推流只在有人看的时候才需要出帧。
//! 拉取模型下消费端慢只会看到旧帧，不会积压延迟；没有订阅者时链路完全静默。
//!
//! 数据格式与 teamserver 端点一致：`[1 字节 flags][H.264 Annex-B 负载]`，
//! flags 的 bit0 为关键帧标志。这里只做**零改写的字节搬运**，不解析负载，
//! 因此该命令对 codec 无感知，后续换编码格式也不用改 Rust 侧。
//!
//! 无帧时 teamserver 返回 204，命令统一映射成**空字节数组**：
//! Tauri 的 `IpcResponse` 对 `Option<Response>` 没有实现（`Response` 不实现
//! `Serialize`，拿不到 blanket 实现），空数组是唯一能同时表达「成功」与
//! 「没有数据」的返回形态，前端按 `byteLength === 0` 判空。

use tauri::State;
use tauri::ipc::Response;

use crate::api::{ConnectionState, build_client, describe_error_chain, send_with_connect_retry};

/// 允许的 agent id 最大长度（十六进制字符数，不含 `0x` 前缀）。
///
/// 当前 teamserver 的 agent id 是 32 位十六进制；上限放到 64 位是为了给
/// 未来更宽的 id 留余量，同时挡住超长字符串被拼进 URL 路径。
const AGENT_ID_MAX_DIGITS: usize = 64;

/// 从 `state` 拉取一帧屏幕画面。
///
/// 返回空 `Vec<u8>` 表示「当前还没有完整帧」（对应 teamserver 204）。
#[tauri::command]
pub async fn screen_frame(
    state: State<'_, ConnectionState>,
    agent_id: String,
) -> Result<Response, String> {
    let Some(config) = state.snapshot() else {
        return Err("teamserver connection is not configured".to_string());
    };
    let digits = normalize_agent_id(&agent_id)?;
    let url = format!("{}/api/v1/screen/{digits}/frame", config.base_url);

    let client = build_client(&config)?;
    let response =
        send_with_connect_retry(|| client.get(&url).header("x-api-key", &config.api_key))
            .await
            .map_err(|error| format!("request {url} failed: {}", describe_error_chain(&error)))?;

    let status = response.status();
    // 204 是常态（编码器还没产出第一个完整帧），不能当成错误。
    if status.as_u16() == 204 {
        return Ok(Response::new(Vec::<u8>::new()));
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{url} returned HTTP {}: {body}", status.as_u16()));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("failed to read body from {url}: {error}"))?;
    Ok(Response::new(bytes.to_vec()))
}

/// 规范化 agent id：去掉首尾空白与可选 `0x` 前缀，校验剩下全是十六进制字符。
///
/// 为什么要白名单校验：id 会被直接拼进 URL 路径。只放十六进制字符可以
/// 彻底排除 `../`、`?`、`#` 这类能改变请求语义的输入，不需要再做 URL 编码。
fn normalize_agent_id(agent_id: &str) -> Result<String, String> {
    let trimmed = agent_id.trim();
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    if digits.is_empty() {
        return Err("agent id 不能为空".to_string());
    }
    if digits.len() > AGENT_ID_MAX_DIGITS {
        return Err(format!("agent id 过长（最多 {AGENT_ID_MAX_DIGITS} 位十六进制）"));
    }
    if !digits.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(format!("agent id 必须是十六进制：{agent_id}"));
    }
    Ok(digits.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 正常 id 原样通过，`0x` 前缀被剥掉。
    #[test]
    fn accepts_hex_id_with_optional_prefix() {
        assert_eq!(normalize_agent_id("0012ab34").expect("应接受"), "0012ab34");
        assert_eq!(normalize_agent_id(" 0xDEADBEEF ").expect("应接受"), "DEADBEEF");
    }

    /// 路径分隔符、查询符等必须被拒绝，不能拼进 URL。
    #[test]
    fn rejects_path_traversal_and_empty() {
        assert!(normalize_agent_id("../agents").is_err());
        assert!(normalize_agent_id("").is_err());
        assert!(normalize_agent_id("abc?x=1").is_err());
        assert!(normalize_agent_id("abc/def").is_err());
    }

    /// 超长 id 拒绝，避免拼出异常长的 URL。
    #[test]
    fn rejects_overlong_id() {
        let overlong = "a".repeat(AGENT_ID_MAX_DIGITS + 1);
        assert!(normalize_agent_id(&overlong).is_err());
    }
}
