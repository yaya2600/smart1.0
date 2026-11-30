//! AI 设置命令：界面直接配置供应商、API 密钥与预算四项。
//!
//! 背景：v2 是单机单用户，改 AI 配置不该再要求用户手改 profile 文件。本命令把
//! 供应商目录、默认供应商、密钥与预算（档位 / 上下文窗口 / 单轮 token / 单轮费用）
//! 写进本地 SQLite 的 `ts_settings` 表；启动时 `smartlink_app` 的 boot 流程读回来，
//! 覆盖 profile 里的 `Ai` 块。
//!
//! 安全边界（必须让用户看见）：按用户明确要求，**API 密钥以明文保存**，不加密、
//! 不做哈希。任何拿到该 `.sqlite` 文件的人都能直接读出完整 key。界面只展示末四位，
//! 命令返回值也绝不回传整串密钥；日志只记录供应商 ID 与条数。
//!
//! 保存后需重启进程才生效：AI 运行时在 boot 阶段一次性装配，运行期不热重载。

use std::collections::HashSet;
use std::sync::Arc;

use red_cell_common::config::{AiBudgetConfig, AiProviderConfig};
use serde_json::{Map, Value, json};
use smartlink_app::Core;
use smartlink_core::database::TeamserverError;
use tauri::State;
use tracing::{info, warn};

use super::ai_budget::{budget_to_json, parse_budget};
use super::ai_providers::{parse_providers, provider_to_json, string_list, text};

/// 密钥末四位展示长度；只用于界面辨认，不构成任何保护。
const KEY_TAIL_CHARS: usize = 4;

/// 读取当前 AI 设置，供设置页渲染。
///
/// 首次打开（设置表里还没有供应商）时回落到 profile 的生效配置，这样页面
/// 不会显示成空表，用户能直接看到现有供应商再改。预算四项同理。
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

    // 预算四项：DB 有值优先；读到坏值时告警回落默认，避免把设置页锁死无法修复（T3）。
    let saved_budget = load_budget_resilient(&settings).await?;
    let budget = saved_budget
        .or_else(|| core.cfg.ai.as_ref().map(AiBudgetConfig::from_ai))
        .unwrap_or_default();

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
        "budget": budget_to_json(&budget),
    }))
}

/// 保存 AI 设置。
///
/// 入参（camelCase，与设置页一致）：
/// - `providers`: 供应商数组，字段见 [`provider_to_json`]；每项可选带 `key`
///   表示要写入的新密钥，留空则保留库里的旧值；
/// - `defaultProvider`: 默认供应商 ID，不在列表里时自动回落到第一个；
/// - `removedIds`: 额外要清理密钥的旧供应商 ID（删除按钮记录下来的）；
///   已不在新列表里的旧 ID 同样会被清理，双保险；
/// - `budget`: 预算四项；整个字段缺失时不动库，兼容只改供应商的旧界面。
#[tauri::command]
pub async fn ai_settings_set(state: State<'_, Arc<Core>>, payload: Value) -> Result<Value, String> {
    let root =
        payload.as_object().ok_or_else(|| "INVALID_ARGS: 设置内容必须是 JSON 对象".to_owned())?;
    let submitted = parse_providers(root.get("providers"))?;
    let requested_default = text(root.get("defaultProvider")).unwrap_or_default();
    let removed: Vec<String> = string_list(root.get("removedIds"));

    let core = state.inner();
    let settings = core.db.settings();

    // T3：任何写库/删密钥之前先校验预算参数，非法预算直接拒收，绝不留半套配置或误删旧密钥。
    let parsed_budget = if let Some(raw) = root.get("budget") {
        let fallback = load_budget_resilient(&settings)
            .await?
            .or_else(|| core.cfg.ai.as_ref().map(AiBudgetConfig::from_ai))
            .unwrap_or_default();
        Some(parse_budget(Some(raw), &fallback)?)
    } else {
        None
    };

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

    // 预算参数已在前置阶段校验通过，这里只做落库。
    let budget_saved = if let Some(budget) = parsed_budget.as_ref() {
        settings.save_ai_budget(budget).await.map_err(db_error)?;
        true
    } else {
        false
    };

    info!(
        providers = configs.len(),
        default_provider = %effective_default,
        cleared_secrets = stale.len(),
        budget_saved,
        "AI 设置已保存（密钥明文落库，重启后生效）"
    );
    Ok(json!({ "restartRequired": true, "defaultProvider": effective_default }))
}

/// 取密钥末四位；不足四位时整串返回（界面仍只展示这几位）。
fn tail4(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    let start = chars.len().saturating_sub(KEY_TAIL_CHARS);
    chars[start..].iter().collect()
}

/// 容错读取预算设置（T3）：持久化坏值只打 `warn!` 并返回 `None` 回落默认值，
/// 保证设置页始终可打开并覆盖修复；真实 SQLite I/O 故障仍按错误透传。
async fn load_budget_resilient(
    settings: &smartlink_core::database::SettingsRepository,
) -> Result<Option<AiBudgetConfig>, String> {
    classify_budget_load(settings.load_ai_budget().await)
}

/// 将预算读取结果映射为容错返回值，便于单测直接验证 T3 降级语义。
fn classify_budget_load(
    result: Result<Option<AiBudgetConfig>, TeamserverError>,
) -> Result<Option<AiBudgetConfig>, String> {
    match result {
        Ok(budget) => Ok(budget),
        Err(TeamserverError::InvalidPersistedValue { field, message }) => {
            warn!(%field, %message, "读取持久化 AI 预算遇到非法值，回落默认值以允许界面修复");
            Ok(None)
        }
        Err(other) => Err(db_error(other)),
    }
}

/// 数据库错误统一前缀，便于前端区分“参数错”与“存储失败”。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写本地设置失败：{error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 末四位只用于辨认，不能把短 key 整串当成“末四位”以外的信息泄露出去；
    /// 这里同时固定不足四位时整串返回的边界行为。
    #[test]
    fn tail4_reports_last_four_chars() {
        assert_eq!(tail4("sk-1234567890"), "7890");
        assert_eq!(tail4("abc"), "abc");
        assert_eq!(tail4(""), "");
    }

    /// T3：持久化预算出现坏值时应降级返回 `Ok(None)` 而非把设置页锁死。
    #[test]
    fn classify_budget_load_recovers_from_invalid_persisted_value() {
        let corrupt = Err(TeamserverError::InvalidPersistedValue {
            field: "ai.budget.tier",
            message: "unknown tier".to_owned(),
        });
        assert_eq!(classify_budget_load(corrupt), Ok(None));
    }

    /// T3：合法预算原样保留，非校验类数据库故障继续报错透传。
    #[test]
    fn classify_budget_load_preserves_valid_and_propagates_other_errors() {
        let default_budget = AiBudgetConfig::default();
        assert_eq!(
            classify_budget_load(Ok(Some(default_budget.clone()))),
            Ok(Some(default_budget))
        );
        let other = Err(TeamserverError::InvalidDatabasePath {
            path: std::path::PathBuf::from("broken.sqlite"),
        });
        let err = classify_budget_load(other).expect_err("真实存储错误必须透传");
        assert!(err.starts_with("DATABASE:"));
    }
}
