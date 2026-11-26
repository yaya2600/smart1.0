//! AI 预算四项在 `ts_settings` 里的持久化。
//!
//! profile 废除后，档位 / 上下文窗口上限 / 单轮 token / 单轮费用不再写在
//! `.yaotl` 里，统一存进设置表。四个键分开存（而不是一整段 JSON），便于
//! 排查时一眼看出是哪一项被改坏，也便于单独修一条。
//!
//! 这里只调用 `SettingsRepository` 的 `get` / `set`，不直接碰连接池。

use red_cell_common::config::AiBudgetConfig;

use super::error::TeamserverError;
use super::settings::SettingsRepository;

/// 默认上下文档位（`standard` / `extended` / `deep`）。
pub const KEY_AI_BUDGET_TIER: &str = "ai.budget.tier";

/// 单次 run 允许的模型上下文窗口硬上限（token）。
pub const KEY_AI_BUDGET_MAX_CONTEXT_TOKENS: &str = "ai.budget.max_context_tokens";

/// 单次 run 累计允许消耗的 token。
pub const KEY_AI_BUDGET_MAX_RUN_TOKENS: &str = "ai.budget.max_run_tokens";

/// 单次 run 的费用上限（美元）；空串表示不限。
pub const KEY_AI_BUDGET_MAX_RUN_COST_USD: &str = "ai.budget.max_run_cost_usd";

impl SettingsRepository {
    /// 读出预算四项。
    ///
    /// - 四个键一个都没有：返回 `None`，调用方继续用默认值或 profile 原值；
    /// - 缺个别键：缺的项用 `AiBudgetConfig::default()` 补齐后返回 `Some`；
    /// - 数字解析不了：报错而不是静默吞掉，避免“设置看着生效、实际跑的是别的值”。
    pub async fn load_ai_budget(&self) -> Result<Option<AiBudgetConfig>, TeamserverError> {
        let tier = self.get(KEY_AI_BUDGET_TIER).await?;
        let max_context = self.get(KEY_AI_BUDGET_MAX_CONTEXT_TOKENS).await?;
        let max_run = self.get(KEY_AI_BUDGET_MAX_RUN_TOKENS).await?;
        let cost = self.get(KEY_AI_BUDGET_MAX_RUN_COST_USD).await?;

        if tier.is_none() && max_context.is_none() && max_run.is_none() && cost.is_none() {
            return Ok(None);
        }

        let defaults = AiBudgetConfig::default();
        let mut budget = AiBudgetConfig::default();

        // 档位只做 trim + 小写；未知档位留给运行期 warn 后回落 standard，
        // 这样手改坏一个字符串不会把启动卡死。
        if let Some(raw) = tier {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                budget.context_tier = trimmed.to_ascii_lowercase();
            }
        }
        if let Some(raw) = max_context {
            budget.max_context_tokens = parse_token_limit(
                KEY_AI_BUDGET_MAX_CONTEXT_TOKENS,
                &raw,
                defaults.max_context_tokens,
            )?;
        }
        if let Some(raw) = max_run {
            budget.max_run_tokens =
                parse_token_limit(KEY_AI_BUDGET_MAX_RUN_TOKENS, &raw, defaults.max_run_tokens)?;
        }
        if let Some(raw) = cost {
            budget.max_run_cost_usd = parse_cost(&raw)?;
        }

        Ok(Some(budget))
    }

    /// 保存预算四项；任何一项都写成一行，费用为空时写空串表示不限。
    pub async fn save_ai_budget(&self, budget: &AiBudgetConfig) -> Result<(), TeamserverError> {
        self.set(KEY_AI_BUDGET_TIER, &budget.context_tier).await?;
        self.set(KEY_AI_BUDGET_MAX_CONTEXT_TOKENS, &budget.max_context_tokens.to_string()).await?;
        self.set(KEY_AI_BUDGET_MAX_RUN_TOKENS, &budget.max_run_tokens.to_string()).await?;
        let cost = budget.max_run_cost_usd.map(|value| value.to_string()).unwrap_or_default();
        self.set(KEY_AI_BUDGET_MAX_RUN_COST_USD, &cost).await
    }
}

/// 解析 token 上限；空串回落默认值，非法或 0 直接报错。
fn parse_token_limit(
    field: &'static str,
    raw: &str,
    fallback: usize,
) -> Result<usize, TeamserverError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(fallback);
    }
    let value = trimmed.parse::<usize>().map_err(|err| TeamserverError::InvalidPersistedValue {
        field,
        message: err.to_string(),
    })?;
    if value == 0 {
        return Err(TeamserverError::InvalidPersistedValue {
            field,
            message: "token 上限必须大于 0".to_owned(),
        });
    }
    Ok(value)
}

/// 解析费用上限；空串 = 不限，非法或负数直接报错。
fn parse_cost(raw: &str) -> Result<Option<f64>, TeamserverError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value = trimmed.parse::<f64>().map_err(|err| TeamserverError::InvalidPersistedValue {
        field: KEY_AI_BUDGET_MAX_RUN_COST_USD,
        message: err.to_string(),
    })?;
    if !value.is_finite() || value < 0.0 {
        return Err(TeamserverError::InvalidPersistedValue {
            field: KEY_AI_BUDGET_MAX_RUN_COST_USD,
            message: format!("费用上限必须是非负有限数，读到 `{trimmed}`"),
        });
    }
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    /// 起一个内存库，并返回可用的仓储。
    async fn test_repo() -> SettingsRepository {
        let db = Database::connect_in_memory().await.expect("db");
        SettingsRepository::new(db.pool().clone())
    }

    /// 一条都没写过时必须返回 `None`，让调用方知道“用户没设过”。
    #[tokio::test]
    async fn missing_rows_returns_none() {
        let repo = test_repo().await;
        assert!(repo.load_ai_budget().await.expect("load").is_none());
    }

    /// 写进去再读出来必须一致，包含费用为 `None` 的往返。
    #[tokio::test]
    async fn roundtrip_including_unlimited_cost() {
        let repo = test_repo().await;

        let budget = AiBudgetConfig {
            context_tier: "extended".to_owned(),
            max_context_tokens: 400_000,
            max_run_tokens: 250_000,
            max_run_cost_usd: Some(3.5),
        };
        repo.save_ai_budget(&budget).await.expect("save");
        assert_eq!(repo.load_ai_budget().await.expect("load"), Some(budget.clone()));

        let mut unlimited = budget;
        unlimited.max_run_cost_usd = None;
        repo.save_ai_budget(&unlimited).await.expect("save unlimited");
        let loaded = repo.load_ai_budget().await.expect("load unlimited").expect("some");
        assert_eq!(loaded.max_run_cost_usd, None);
        assert_eq!(loaded.context_tier, "extended");
    }

    /// 只写了一部分键时，缺的项用默认值补齐，而不是整体丢弃。
    #[tokio::test]
    async fn partial_rows_fill_defaults() {
        let repo = test_repo().await;
        repo.set(KEY_AI_BUDGET_TIER, "deep").await.expect("set tier");

        let loaded = repo.load_ai_budget().await.expect("load").expect("some");
        let defaults = AiBudgetConfig::default();
        assert_eq!(loaded.context_tier, "deep");
        assert_eq!(loaded.max_context_tokens, defaults.max_context_tokens);
        assert_eq!(loaded.max_run_tokens, defaults.max_run_tokens);
        assert_eq!(loaded.max_run_cost_usd, None);
    }

    /// 手改坏的数字必须报错，不能静默当成默认值。
    #[tokio::test]
    async fn garbage_number_is_an_error() {
        let repo = test_repo().await;
        repo.set(KEY_AI_BUDGET_MAX_RUN_TOKENS, "abc").await.expect("set");
        assert!(repo.load_ai_budget().await.is_err());
    }
}
