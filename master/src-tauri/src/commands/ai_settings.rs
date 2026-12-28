//! AI 设置命令：界面直接配置供应商、API 密钥与预算四项。
//!
//! 本文件属于 L5 薄壳：只负责前端 JSON 契约校验与响应格式化，
//! 全部 SQLite 读写与废弃密钥清理均委托给 `Core::load_ai_settings` / `Core::save_ai_settings`。

use std::sync::Arc;

use serde_json::{Map, Value, json};
use smartlink_app::Core;
use smartlink_app::core::ai_settings::{AiProviderSubmission, AiSettingsSaveInput};
use smartlink_core::database::TeamserverError;
use tauri::State;

use super::ai_budget::{budget_to_json, parse_budget};
use super::ai_providers::{parse_providers, provider_to_json, string_list, text};

/// 读取当前 AI 设置，供设置页渲染。
#[tauri::command]
pub async fn ai_settings_get(state: State<'_, Arc<Core>>) -> Result<Value, String> {
    let snapshot = state.load_ai_settings().await.map_err(db_error)?;
    let secret_status: Map<String, Value> = snapshot
        .secret_status
        .into_iter()
        .map(|(id, status)| {
            let value = match status.tail4 {
                Some(tail) if status.has_key => json!({ "hasKey": true, "tail4": tail }),
                _ => json!({ "hasKey": false, "tail4": Value::Null }),
            };
            (id, value)
        })
        .collect();

    Ok(json!({
        "providers": snapshot.providers.iter().map(provider_to_json).collect::<Vec<_>>(),
        "defaultProvider": snapshot.default_provider,
        "secretStatus": secret_status,
        "budget": budget_to_json(&snapshot.budget),
    }))
}

/// 保存 AI 设置。
///
/// T3 约束：任何写库/删密钥之前先校验预算参数，非法预算直接拒收，绝不留半套配置或误删旧密钥。
#[tauri::command]
pub async fn ai_settings_set(state: State<'_, Arc<Core>>, payload: Value) -> Result<Value, String> {
    let root =
        payload.as_object().ok_or_else(|| "INVALID_ARGS: 设置内容必须是 JSON 对象".to_owned())?;
    let submitted = parse_providers(root.get("providers"))?;
    let requested_default = text(root.get("defaultProvider")).unwrap_or_default();
    let removed_ids: Vec<String> = string_list(root.get("removedIds"));

    let core = state.inner();
    let parsed_budget = if let Some(raw) = root.get("budget") {
        let fallback = core.load_effective_ai_budget().await.map_err(db_error)?;
        Some(parse_budget(Some(raw), &fallback)?)
    } else {
        None
    };

    let providers = submitted
        .into_iter()
        .map(|item| AiProviderSubmission { config: item.config, key: item.key })
        .collect();
    let outcome = core
        .save_ai_settings(AiSettingsSaveInput {
            providers,
            requested_default,
            removed_ids,
            budget: parsed_budget,
        })
        .await
        .map_err(db_error)?;

    Ok(json!({ "restartRequired": false, "defaultProvider": outcome.default_provider }))
}

/// 数据库错误统一前缀，便于前端区分“参数错”与“存储失败”。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写本地设置失败：{error}")
}

#[cfg(test)]
mod tests {
    use smartlink_app::core::ai_settings::{classify_budget_load, secret_tail4};

    #[test]
    fn tail4_reports_last_four_chars() {
        assert_eq!(secret_tail4("sk-1234567890"), "7890");
        assert_eq!(secret_tail4("abc"), "abc");
        assert_eq!(secret_tail4(""), "");
    }

    #[test]
    fn classify_budget_load_recovers_from_invalid_persisted_value() {
        let corrupt = Err(smartlink_core::database::TeamserverError::InvalidPersistedValue {
            field: "ai.budget.tier",
            message: "unknown tier".to_owned(),
        });
        assert_eq!(classify_budget_load(corrupt).expect("坏值应回落"), None);
    }
}
