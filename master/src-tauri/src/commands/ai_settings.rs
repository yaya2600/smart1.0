//! AI 供应商设置命令：界面直接配置供应商与 API 密钥。
//!
//! 背景：v2 是单机单用户，改 AI 配置不该再要求用户手改 profile 文件。本命令把
//! 供应商目录、默认供应商与密钥写进本地 SQLite 的 `ts_settings` 表；启动时
//! `smartlink_app` 的 boot 流程读回来，覆盖 profile 里的 `Ai.Providers`。
//!
//! 安全边界（必须让用户看见）：按用户明确要求，**API 密钥以明文保存**，不加密、
//! 不做哈希。任何拿到该 `.sqlite` 文件的人都能直接读出完整 key。界面只展示末四位，
//! 命令返回值也绝不回传整串密钥；日志只记录供应商 ID 与条数。
//!
//! 保存后需重启进程才生效：AI 运行时在 boot 阶段一次性装配，运行期不热重载。

use std::collections::HashSet;
use std::sync::Arc;

use red_cell_common::config::AiProviderConfig;
use serde_json::{Map, Value, json};
use smartlink_app::Core;
use smartlink_core::database::TeamserverError;
use tauri::State;
use tracing::info;

/// 允许的协议类型；与 `core/src/ai` 里的协议分支一一对应。
const KINDS: [&str; 2] = ["openai", "anthropic"];

/// 空 `apiKeyEnv` 时的兜底环境变量名；与 profile 默认值保持一致。
const DEFAULT_API_KEY_ENV: &str = "RC_AI_API_KEY";

/// 空 `maxTokens` 时的兜底单次回复上限；与 profile 默认值保持一致。
const DEFAULT_MAX_TOKENS: u32 = 8192;

/// 密钥末四位展示长度；只用于界面辨认，不构成任何保护。
const KEY_TAIL_CHARS: usize = 4;

/// 一条待保存的供应商：非秘密配置 + 界面本次输入的新密钥。
#[derive(Debug)]
struct SubmittedProvider {
    /// 要落库的供应商配置（不含密钥）。
    config: AiProviderConfig,
    /// 界面本次输入的新 key；`None` 表示“留空 = 保持原值不动”。
    key: Option<String>,
}

/// 读取当前 AI 供应商设置，供设置页渲染。
///
/// 首次打开（设置表里还没有供应商）时回落到 profile 的生效配置，这样页面
/// 不会显示成空表，用户能直接看到现有供应商再改。
#[tauri::command]
pub async fn ai_settings_get(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let core = state.inner();
    let settings = core.db.settings();

    let providers = match settings.load_ai_providers().await.map_err(db_error)? {
        Some(list) => list,
        // 从未在界面保存过：用启动时生效的 profile 配置做初值。
        None => core.cfg.ai.as_ref().map(|ai| ai.providers.clone()).unwrap_or_default(),
    };
    let default_provider =
        settings.load_ai_default_provider().await.map_err(db_error)?.unwrap_or_else(|| {
            core.cfg.ai.as_ref().map(|ai| ai.default_provider.clone()).unwrap_or_default()
        });

    // 只回“有没有 key + 末四位”，完整密钥不出数据库。
    let secrets = settings.load_ai_secrets().await.map_err(db_error)?;
    let secret_status: Map<String, Value> = providers
        .iter()
        .map(|provider| {
            let status = match secrets.get(&provider.id) {
                Some(secret) => json!({ "hasKey": true, "tail4": tail4(secret) }),
                None => json!({ "hasKey": false, "tail4": Value::Null }),
            };
            (provider.id.clone(), status)
        })
        .collect();

    Ok(json!({
        "providers": providers.iter().map(provider_to_json).collect::<Vec<_>>(),
        "defaultProvider": default_provider,
        "secretStatus": secret_status,
    }))
}

/// 保存 AI 供应商设置。
///
/// 入参（camelCase，与设置页一致）：
/// - `providers`: 供应商数组，字段见 [`provider_to_json`]；每项可选带 `key`
///   表示要写入的新密钥，留空则保留库里的旧值；
/// - `defaultProvider`: 默认供应商 ID，不在列表里时自动回落到第一个；
/// - `removedIds`: 额外要清理密钥的旧供应商 ID（删除按钮记录下来的）；
///   已不在新列表里的旧 ID 同样会被清理，双保险。
#[tauri::command]
pub async fn ai_settings_set(state: State<'_, Arc<Core>>, payload: Value) -> Result<Value, String> {
    let root =
        payload.as_object().ok_or_else(|| "INVALID_ARGS: 设置内容必须是 JSON 对象".to_owned())?;
    let submitted = parse_providers(root.get("providers"))?;
    let requested_default = text(root.get("defaultProvider")).unwrap_or_default();
    let removed: Vec<String> = string_list(root.get("removedIds"));

    let settings = state.inner().db.settings();
    let configs: Vec<AiProviderConfig> = submitted.iter().map(|item| item.config.clone()).collect();

    // 先写非秘密字段：即使随后写密钥失败，下次保存也会整体覆盖，不会留下半套配置。
    settings.save_ai_providers(&configs).await.map_err(db_error)?;

    // 默认供应商必须存在于列表里，否则运行期取不到任何客户端。
    let effective_default = if configs.iter().any(|item| item.id == requested_default) {
        requested_default
    } else {
        configs.first().map(|item| item.id.clone()).unwrap_or_default()
    };
    settings.save_ai_default_provider(&effective_default).await.map_err(db_error)?;

    // 只写用户真正输入了内容的 key；空串视为“保持原值”。
    for item in &submitted {
        if let Some(key) = item.key.as_deref() {
            settings.save_ai_secret(&item.config.id, key).await.map_err(db_error)?;
        }
    }

    // 清理删除项：显式 removedIds + 保存后已不存在的旧 ID，避免密钥残留在库里。
    let mut stale: HashSet<String> = removed.into_iter().collect();
    for (id, _) in settings.load_ai_secrets().await.map_err(db_error)? {
        if !configs.iter().any(|item| item.id == id) {
            stale.insert(id);
        }
    }
    for id in &stale {
        settings.delete_ai_secret(id).await.map_err(db_error)?;
    }

    info!(
        providers = configs.len(),
        default_provider = %effective_default,
        cleared_secrets = stale.len(),
        "AI 供应商设置已保存（密钥明文落库，重启后生效）"
    );
    Ok(json!({ "restartRequired": true, "defaultProvider": effective_default }))
}

/// 把一条供应商配置拍平成前端使用的 camelCase JSON。
///
/// `apiKeyEnv` / `apiKeyFile` 只读透传：环境变量与凭证文件仍按原逻辑生效，
/// 设置页只展示、不编辑。
fn provider_to_json(provider: &AiProviderConfig) -> Value {
    json!({
        "id": provider.id,
        "label": provider.label,
        "kind": provider.kind,
        "baseUrl": provider.base_url,
        "models": provider.models,
        "defaultModel": provider.default_model,
        "maxTokens": provider.max_tokens,
        "contextWindowTokens": provider.context_window_tokens,
        "outputReserveTokens": provider.output_reserve_tokens,
        "inputPricePerMillion": provider.input_price_per_million,
        "outputPricePerMillion": provider.output_price_per_million,
        "cachedInputPricePerMillion": provider.cached_input_price_per_million,
        "apiKeyEnv": provider.api_key_env,
        "apiKeyFile": provider.api_key_file,
    })
}

/// 解析并校验前端提交的供应商数组。
///
/// 校验口径：ID 非空且唯一、协议类型受支持、`baseUrl` 非空、至少一个模型。
/// 默认模型不在模型列表里时不报错，直接回落到第一个模型——用户手填模型名
/// 打错一个字母就拒绝保存，体验比自动纠正更差。
fn parse_providers(value: Option<&Value>) -> Result<Vec<SubmittedProvider>, String> {
    let Some(Value::Array(items)) = value else {
        return Err("INVALID_ARGS: providers 必须是数组".to_owned());
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut parsed = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let map = item
            .as_object()
            .ok_or_else(|| format!("INVALID_ARGS: 第 {} 个供应商不是对象", index + 1))?;

        let id = require_text(map, "id")?;
        if !seen.insert(id.clone()) {
            return Err(format!("INVALID_ARGS: 供应商 ID 重复：{id}"));
        }

        let kind = text(map.get("kind"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| KINDS[0].to_owned());
        if !KINDS.contains(&kind.as_str()) {
            return Err(format!("INVALID_ARGS: 供应商 {id} 的协议类型必须是 openai 或 anthropic"));
        }

        let base_url = require_text(map, "baseUrl")?;
        let models = string_list(map.get("models"));
        if models.is_empty() {
            return Err(format!("INVALID_ARGS: 供应商 {id} 至少要填一个模型"));
        }

        let default_model = text(map.get("defaultModel"))
            .filter(|value| models.contains(value))
            .unwrap_or_else(|| models[0].clone());
        let label =
            text(map.get("label")).filter(|value| !value.is_empty()).unwrap_or_else(|| id.clone());
        let api_key_env = text(map.get("apiKeyEnv"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_API_KEY_ENV.to_owned());
        let api_key_file = text(map.get("apiKeyFile")).unwrap_or_default();
        let key = text(map.get("key")).filter(|value| !value.is_empty());

        parsed.push(SubmittedProvider {
            config: AiProviderConfig {
                id,
                label,
                kind,
                base_url,
                api_key_env,
                api_key_file,
                models,
                default_model,
                max_tokens: opt_u32(map.get("maxTokens")).unwrap_or(DEFAULT_MAX_TOKENS),
                context_window_tokens: opt_usize(map.get("contextWindowTokens")),
                output_reserve_tokens: opt_usize(map.get("outputReserveTokens")),
                input_price_per_million: opt_f64(map.get("inputPricePerMillion")),
                output_price_per_million: opt_f64(map.get("outputPricePerMillion")),
                cached_input_price_per_million: opt_f64(map.get("cachedInputPricePerMillion")),
            },
            key,
        });
    }
    Ok(parsed)
}

/// 取一个字符串字段并去掉首尾空白；类型不对或缺失返回 `None`。
fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(|value| value.trim().to_owned())
}

/// 取一个必填字符串字段；缺失或空白时报参数错误。
fn require_text(map: &Map<String, Value>, field: &str) -> Result<String, String> {
    text(map.get(field))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("INVALID_ARGS: 供应商缺少 {field}"))
}

/// 取字符串数组，去空白、去空项、去重，保持输入顺序。
fn string_list(value: Option<&Value>) -> Vec<String> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str().map(str::trim) else {
            continue;
        };
        if text.is_empty() || out.iter().any(|existing| existing == text) {
            continue;
        }
        out.push(text.to_owned());
    }
    out
}

/// 取正整数；0 或类型不对视为未填。
fn opt_u32(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_u64)
        .and_then(|raw| u32::try_from(raw).ok())
        .filter(|parsed| *parsed > 0)
}

/// 取正整数的 usize 形态（token 预算类字段）。
fn opt_usize(value: Option<&Value>) -> Option<usize> {
    value.and_then(Value::as_u64).and_then(|raw| usize::try_from(raw).ok())
}

/// 取浮点数（价格类字段）；整数与浮点都接受。
fn opt_f64(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// 取密钥末四位；不足四位时整串返回（界面仍只展示这几位）。
fn tail4(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    let start = chars.len().saturating_sub(KEY_TAIL_CHARS);
    chars[start..].iter().collect()
}

/// 数据库错误统一前缀，便于前端区分“参数错”与“存储失败”。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写本地设置失败：{error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认模型写错时回落到第一个模型，而不是拒绝保存。
    #[test]
    fn default_model_falls_back_to_first_model() {
        let payload = json!([{
            "id": "deepseek",
            "kind": "openai",
            "baseUrl": "https://api.deepseek.com/v1",
            "models": ["deepseek-chat", "deepseek-reasoner"],
            "defaultModel": "typo-model",
        }]);
        let parsed = parse_providers(Some(&payload)).expect("应能解析");
        assert_eq!(parsed[0].config.default_model, "deepseek-chat");
        assert_eq!(parsed[0].config.label, "deepseek", "未填显示名时回落到 ID");
    }

    /// ID 重复必须报错，否则运行期按 ID 取密钥会互相覆盖。
    #[test]
    fn duplicate_provider_id_is_rejected() {
        let payload = json!([
            { "id": "a", "baseUrl": "https://a.invalid/v1", "models": ["m"] },
            { "id": "a", "baseUrl": "https://b.invalid/v1", "models": ["m"] },
        ]);
        let error = parse_providers(Some(&payload)).expect_err("重复 ID 应被拒绝");
        assert!(error.contains("重复"), "错误信息应说明重复：{error}");
    }

    /// 空 key 不能被当成“要写入空密钥”，否则会覆盖掉库里已有的 key。
    #[test]
    fn blank_key_means_keep_existing() {
        let payload = json!([{
            "id": "a",
            "baseUrl": "https://a.invalid/v1",
            "models": ["m"],
            "key": "   ",
        }]);
        let parsed = parse_providers(Some(&payload)).expect("应能解析");
        assert!(parsed[0].key.is_none());
    }

    /// 末四位只用于辨认，不能把短 key 整串当成“末四位”以外的信息泄露出去；
    /// 这里同时固定不足四位时整串返回的边界行为。
    #[test]
    fn tail4_reports_last_four_chars() {
        assert_eq!(tail4("sk-1234567890"), "7890");
        assert_eq!(tail4("abc"), "abc");
        assert_eq!(tail4(""), "");
    }
}
