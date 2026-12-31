//! AI 设置读写编排（L5 命令层统一经 `Core` 访问，不直连 `core.db.settings()`）。
//!
//! 职责边界：
//! - 读路径：从 `ts_settings` 聚合供应商目录、默认供应商、密钥摘要（仅 `has_key` + `tail4`）与预算四项，
//!   首次未保存时回落 `core.cfg.ai`，预算遇到坏值时告警回落默认（T3）；
//! - 写路径：先落非秘密字段与默认供应商、再按需写入非空新密钥并清理废弃密钥、最后落预算。

use std::collections::{BTreeMap, HashSet};

use red_cell_common::config::{AiBudgetConfig, AiConfig, AiProviderConfig};
use smartlink_core::database::TeamserverError;
use tracing::{info, warn};

use super::Core;

/// 密钥末四位展示长度；只用于界面辨认，不构成任何保护。
const KEY_TAIL_CHARS: usize = 4;

/// 单个供应商密钥的脱敏状态；完整密钥绝不离开 `Core`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiSecretStatus {
    /// 库里是否已存有该供应商的密钥。
    pub has_key: bool,
    /// 密钥末四位（不足四位时原样返回）；无密钥时为 `None`。
    pub tail4: Option<String>,
}

/// 读取 AI 设置页所需的完整快照。
#[derive(Debug, Clone)]
pub struct AiSettingsSnapshot {
    /// 当前生效的供应商列表。
    pub providers: Vec<AiProviderConfig>,
    /// 默认供应商 ID。
    pub default_provider: String,
    /// 按供应商 ID 索引的密钥脱敏状态。
    pub secret_status: BTreeMap<String, AiSecretStatus>,
    /// 当前生效的预算四项。
    pub budget: AiBudgetConfig,
}

/// 单条待保存的供应商配置及其可选明文密钥。
#[derive(Debug, Clone)]
pub struct AiProviderSubmission {
    /// 已校验的供应商配置。
    pub config: AiProviderConfig,
    /// 新写入的明文密钥；`None` 表示保留库里原有密钥不动。
    pub key: Option<String>,
}

/// 保存 AI 设置的入参（预算字段已由调用方前置校验通过，保证 T3 原子防误删）。
#[derive(Debug, Clone)]
pub struct AiSettingsSaveInput {
    /// 提交的供应商列表。
    pub providers: Vec<AiProviderSubmission>,
    /// 期望的默认供应商 ID；不在列表里时自动回落第一项。
    pub requested_default: String,
    /// 显式删除的旧供应商 ID；会与「不在新列表里的旧 ID」合并清理密钥。
    pub removed_ids: Vec<String>,
    /// 本次要覆盖写入的预算四项；`None` 表示不改动预算表项。
    pub budget: Option<AiBudgetConfig>,
}

/// 保存 AI 设置后的回显结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiSettingsSaveOutcome {
    /// 实际落库的默认供应商 ID。
    pub default_provider: String,
    /// 清理掉的废弃密钥数量。
    pub cleared_secrets: usize,
    /// 本次是否写入了预算配置。
    pub budget_saved: bool,
}

/// 取密钥末四位；不足四位时整串返回（界面仍只展示这几位）。
pub fn secret_tail4(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    let start = chars.len().saturating_sub(KEY_TAIL_CHARS);
    chars[start..].iter().collect()
}

/// 将预算读取结果映射为容错返回值（T3）：持久化坏值只告警并回落默认值，
/// 真实 SQLite I/O 故障仍按错误透传。
pub fn classify_budget_load(
    result: Result<Option<AiBudgetConfig>, TeamserverError>,
) -> Result<Option<AiBudgetConfig>, TeamserverError> {
    match result {
        Ok(budget) => Ok(budget),
        Err(TeamserverError::InvalidPersistedValue { field, message }) => {
            warn!(%field, %message, "读取持久化 AI 预算遇到非法值，回落默认值以允许界面修复");
            Ok(None)
        }
        Err(other) => Err(other),
    }
}

impl Core {
    /// 读取当前有效 AI 预算（T3 容错：坏值告警回落配置默认值），供保存前校验基准使用。
    pub async fn load_effective_ai_budget(&self) -> Result<AiBudgetConfig, TeamserverError> {
        let settings = self.db.settings();
        let saved = classify_budget_load(settings.load_ai_budget().await)?;
        Ok(saved.or_else(|| self.cfg.ai.as_ref().map(AiBudgetConfig::from_ai)).unwrap_or_default())
    }

    /// 读取 AI 设置页展示快照；首次未保存时回落 `core.cfg.ai`，完整密钥绝不外泄。
    pub async fn load_ai_settings(&self) -> Result<AiSettingsSnapshot, TeamserverError> {
        let settings = self.db.settings();

        let providers = match settings.load_ai_providers().await? {
            Some(list) => list,
            None => self.cfg.ai.as_ref().map(|ai| ai.providers.clone()).unwrap_or_default(),
        };
        let default_provider = settings.load_ai_default_provider().await?.unwrap_or_else(|| {
            self.cfg.ai.as_ref().map(|ai| ai.default_provider.clone()).unwrap_or_default()
        });
        let budget = self.load_effective_ai_budget().await?;

        let secrets = settings.load_ai_secrets().await?;
        let secret_status = providers
            .iter()
            .map(|provider| {
                let status = match secrets.get(&provider.id) {
                    Some(secret) => {
                        AiSecretStatus { has_key: true, tail4: Some(secret_tail4(secret)) }
                    }
                    None => AiSecretStatus { has_key: false, tail4: None },
                };
                (provider.id.clone(), status)
            })
            .collect();

        Ok(AiSettingsSnapshot { providers, default_provider, secret_status, budget })
    }

    /// 保存 AI 供应商、默认项、密钥与预算；写入顺序保证不留孤儿密钥。
    ///
    /// `apiKeyEnv` / `apiKeyFile` 不接受前端覆盖：已有供应商按 ID 回填历史值，
    /// 新供应商保留入参里的安全默认值，防止 WebView 任意指定本机文件作为密钥来源。
    pub async fn save_ai_settings(
        &self,
        input: AiSettingsSaveInput,
    ) -> Result<AiSettingsSaveOutcome, TeamserverError> {
        let settings = self.db.settings();
        let existing_providers = match settings.load_ai_providers().await? {
            Some(list) => list,
            None => self.cfg.ai.as_ref().map(|ai| ai.providers.clone()).unwrap_or_default(),
        };
        let configs: Vec<AiProviderConfig> = input
            .providers
            .iter()
            .map(|item| {
                let mut config = item.config.clone();
                if let Some(previous) =
                    existing_providers.iter().find(|provider| provider.id == config.id)
                {
                    config.api_key_env = previous.api_key_env.clone();
                    config.api_key_file = previous.api_key_file.clone();
                }
                config
            })
            .collect();

        // 先写非秘密字段：即使随后写密钥失败，下次保存也会整体覆盖，不会留下半套配置。
        settings.save_ai_providers(&configs).await?;

        let effective_default = if configs.iter().any(|item| item.id == input.requested_default) {
            input.requested_default
        } else {
            configs.first().map(|item| item.id.clone()).unwrap_or_default()
        };
        settings.save_ai_default_provider(&effective_default).await?;

        // 只写用户真正输入了内容的 key；None 视为「保持原值」。
        for item in &input.providers {
            if let Some(key) = item.key.as_deref() {
                settings.save_ai_secret(&item.config.id, key).await?;
            }
        }

        // 清理显式 removedIds + 保存后已不存在的旧 ID，避免废弃密钥残留在库里。
        let mut stale: HashSet<String> = input.removed_ids.into_iter().collect();
        for (id, _) in settings.load_ai_secrets().await? {
            if !configs.iter().any(|item| item.id == id) {
                stale.insert(id);
            }
        }
        for id in &stale {
            settings.delete_ai_secret(id).await?;
        }

        let budget_saved = if let Some(budget) = input.budget.as_ref() {
            settings.save_ai_budget(budget).await?;
            true
        } else {
            false
        };

        // 组装最新 AI 配置与密钥表并立即热重载运行时，无需重启进程。
        let effective_budget = self.load_effective_ai_budget().await?;
        let mut merged_ai = match self.cfg.ai.clone() {
            Some(mut ai) => {
                ai.providers = configs.clone();
                ai.default_provider = effective_default.clone();
                ai
            }
            None => AiConfig::from_providers(configs.clone(), effective_default.clone()),
        };
        effective_budget.apply_to(&mut merged_ai);
        let latest_secrets = settings.load_ai_secrets().await?;
        self.ai.reload(merged_ai, Some(&latest_secrets))?;

        info!(
            providers = configs.len(),
            default_provider = %effective_default,
            cleared_secrets = stale.len(),
            budget_saved,
            "AI 设置已保存并热生效"
        );
        Ok(AiSettingsSaveOutcome {
            default_provider: effective_default,
            cleared_secrets: stale.len(),
            budget_saved,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_tail4_reports_last_four_chars() {
        assert_eq!(secret_tail4("sk-1234567890"), "7890");
        assert_eq!(secret_tail4("abc"), "abc");
        assert_eq!(secret_tail4(""), "");
    }

    #[test]
    fn classify_budget_load_recovers_from_invalid_persisted_value() {
        let corrupt = Err(TeamserverError::InvalidPersistedValue {
            field: "ai.budget.tier",
            message: "unknown tier".to_owned(),
        });
        assert_eq!(classify_budget_load(corrupt).expect("坏值应回落"), None);
    }

    #[tokio::test]
    async fn save_and_load_ai_settings_roundtrip_and_cleans_stale_secrets() {
        let core = Core::new_for_test().await;
        let provider_a = AiProviderConfig {
            id: "openai".to_owned(),
            label: "测试 OpenAI".to_owned(),
            kind: "openai".to_owned(),
            base_url: "https://api.example.com/v1".to_owned(),
            api_key_env: "RC_AI_API_KEY".to_owned(),
            api_key_file: String::new(),
            models: vec!["gpt-test".to_owned()],
            default_model: "gpt-test".to_owned(),
            max_tokens: 8192,
            context_window_tokens: None,
            output_reserve_tokens: None,
            input_price_per_million: None,
            output_price_per_million: None,
            cached_input_price_per_million: None,
            vision: None,
        };
        let outcome = core
            .save_ai_settings(AiSettingsSaveInput {
                providers: vec![AiProviderSubmission {
                    config: provider_a,
                    key: Some("sk-secret-9876".to_owned()),
                }],
                requested_default: "missing".to_owned(),
                removed_ids: Vec::new(),
                budget: Some(AiBudgetConfig::default()),
            })
            .await
            .expect("保存应成功");
        assert_eq!(outcome.default_provider, "openai", "不存在的默认项应回落到首项");
        assert!(outcome.budget_saved);
        assert!(core.ai.available(), "保存供应商与密钥后运行时应立即热生效");
        assert_eq!(core.ai.status_view().default_provider.as_deref(), Some("openai"));

        let snap = core.load_ai_settings().await.expect("读取应成功");
        assert_eq!(snap.providers.len(), 1);
        assert_eq!(
            snap.secret_status.get("openai"),
            Some(&AiSecretStatus { has_key: true, tail4: Some("9876".to_owned()) })
        );

        // 清空供应商列表时，旧密钥必须被一并清理，运行时立即切回不可用。
        let cleared = core
            .save_ai_settings(AiSettingsSaveInput {
                providers: Vec::new(),
                requested_default: String::new(),
                removed_ids: Vec::new(),
                budget: None,
            })
            .await
            .expect("清空保存应成功");
        assert_eq!(cleared.cleared_secrets, 1);
        assert!(!core.ai.available(), "清空供应商后运行时应立即切回不可用");
        assert!(core.db.settings().load_ai_secrets().await.expect("读取密钥表").is_empty());
    }

    #[tokio::test]
    async fn save_preserves_provider_key_env_and_file() {
        let core = Core::new_for_test().await;
        let make_provider = |api_key_file: &str| AiProviderConfig {
            id: "custom".to_owned(),
            label: "Custom".to_owned(),
            kind: "openai".to_owned(),
            base_url: "https://api.example.com/v1".to_owned(),
            api_key_env: "CUSTOM_ENV".to_owned(),
            api_key_file: api_key_file.to_owned(),
            models: vec!["model-a".to_owned()],
            default_model: "model-a".to_owned(),
            max_tokens: 8192,
            context_window_tokens: None,
            output_reserve_tokens: None,
            input_price_per_million: None,
            output_price_per_million: None,
            cached_input_price_per_million: None,
            vision: None,
        };
        core.save_ai_settings(AiSettingsSaveInput {
            providers: vec![AiProviderSubmission {
                config: make_provider("C:/allowed/key.txt"),
                key: None,
            }],
            requested_default: "custom".to_owned(),
            removed_ids: Vec::new(),
            budget: None,
        })
        .await
        .expect("首次保存应成功");

        core.save_ai_settings(AiSettingsSaveInput {
            providers: vec![AiProviderSubmission {
                config: make_provider("C:/Windows/win.ini"),
                key: None,
            }],
            requested_default: "custom".to_owned(),
            removed_ids: Vec::new(),
            budget: None,
        })
        .await
        .expect("二次保存应成功");

        let saved = core.db.settings().load_ai_providers().await.expect("读取").expect("已保存");
        assert_eq!(saved[0].api_key_file, "C:/allowed/key.txt");
        assert_eq!(saved[0].api_key_env, "CUSTOM_ENV");
    }
}
