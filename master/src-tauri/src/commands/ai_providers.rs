//! AI 供应商入参解析：前端 camelCase 对象 → `AiProviderConfig`。
//!
//! 单独成文件的原因：`ai_settings` 命令已接近 300 非空行上限，再塞进预算逻辑
//! 就超限；而供应商字段校验与预算字段校验是两套互不相干的规则，分开更好读。
//!
//! 本模块同时提供通用的 JSON 取值助手（`text` / `string_list` / `opt_*`），
//! `ai_settings` 命令也在用，保持唯一实现，避免两处 trim 口径不一致。

use std::collections::HashSet;

use red_cell_common::config::AiProviderConfig;
use serde_json::{Map, Value, json};

/// 允许的协议类型；与 `core/src/ai` 里的协议分支一一对应。
pub(super) const KINDS: [&str; 2] = ["openai", "anthropic"];

/// 空 `apiKeyEnv` 时的兜底环境变量名；与 profile 默认值保持一致。
const DEFAULT_API_KEY_ENV: &str = "RC_AI_API_KEY";

/// 空 `maxTokens` 时的兜底单次回复上限；与 profile 默认值保持一致。
const DEFAULT_MAX_TOKENS: u32 = 8192;

/// 一条待保存的供应商：非秘密配置 + 界面本次输入的新密钥。
#[derive(Debug)]
pub(super) struct SubmittedProvider {
    /// 要落库的供应商配置（不含密钥）。
    pub(super) config: AiProviderConfig,
    /// 界面本次输入的新 key；`None` 表示“留空 = 保持原值不动”。
    pub(super) key: Option<String>,
}

/// 把一条供应商配置拍平成前端使用的 camelCase JSON。
///
/// `apiKeyEnv` / `apiKeyFile` 只读透传：环境变量与凭证文件仍按原逻辑生效，
/// 设置页只展示、不编辑。
pub(super) fn provider_to_json(provider: &AiProviderConfig) -> Value {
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
        "vision": provider.vision,
        "apiKeyEnv": provider.api_key_env,
        "apiKeyFile": provider.api_key_file,
    })
}

/// 解析并校验前端提交的供应商数组。
///
/// 校验口径：ID 非空且唯一、协议类型受支持、`baseUrl` 非空、至少一个模型。
/// 默认模型不在模型列表里时不报错，直接回落到第一个模型——用户手填模型名
/// 打错一个字母就拒绝保存，体验比自动纠正更差。
pub(super) fn parse_providers(value: Option<&Value>) -> Result<Vec<SubmittedProvider>, String> {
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
        // `apiKeyEnv` / `apiKeyFile` 只读透传：忽略前端提交值，新供应商固定使用默认环境变量且不绑定本地文件；
        // 已有供应商的历史配置由 Core::save_ai_settings 按 ID 回填保留，避免 WebView 任意指定本机密钥文件。
        let api_key_env = DEFAULT_API_KEY_ENV.to_owned();
        let api_key_file = String::new();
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
                vision: map.get("vision").and_then(Value::as_bool),
            },
            key,
        });
    }
    Ok(parsed)
}

/// 取一个字符串字段并去掉首尾空白；类型不对或缺失返回 `None`。
pub(super) fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(|value| value.trim().to_owned())
}

/// 取一个必填字符串字段；缺失或空白时报参数错误。
fn require_text(map: &Map<String, Value>, field: &str) -> Result<String, String> {
    text(map.get(field))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("INVALID_ARGS: 供应商缺少 {field}"))
}

/// 取字符串数组，去空白、去空项、去重，保持输入顺序。
pub(super) fn string_list(value: Option<&Value>) -> Vec<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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

    /// 前端提交的 apiKeyFile / apiKeyEnv 必须被忽略，避免指定本机任意文件作为密钥来源。
    #[test]
    fn submitted_api_key_file_is_ignored() {
        let payload = json!([{
            "id": "a",
            "baseUrl": "https://a.invalid/v1",
            "models": ["m"],
            "apiKeyEnv": "WIN_PATH",
            "apiKeyFile": "C:/Windows/win.ini",
        }]);
        let parsed = parse_providers(Some(&payload)).expect("应能解析");
        assert_eq!(parsed[0].config.api_key_env, DEFAULT_API_KEY_ENV);
        assert!(parsed[0].config.api_key_file.is_empty());
    }
}
