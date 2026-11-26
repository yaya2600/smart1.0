//! AI 预算配置：默认档位 / 上下文窗口上限 / 单轮 token / 单轮费用。
//!
//! 这四项原先挂在 profile 的 `Ai` 块上；profile 废除后统一落到 DB 设置表
//! `ts_settings`（键前缀 `ai.budget.`），由 `SettingsRepository` 读写，启动时
//! 再写回内存里的 `AiConfig`。运行期只认 `AiConfig`，不再直接读 DB。

use serde::{Deserialize, Serialize};

use super::ai::{
    AiConfig, default_context_tier, default_max_context_tokens, default_max_run_tokens,
};

/// AI 预算四项。缺省值与 `AiConfig` 的同名字段保持一致，避免两处默认漂移。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AiBudgetConfig {
    /// 默认上下文预算档位：`standard` / `extended` / `deep`；缺省 standard。
    #[serde(rename = "ContextTier", alias = "context_tier", default = "default_context_tier")]
    pub context_tier: String,
    /// 单次 run 允许的模型上下文窗口硬上限（token）；默认 1M。
    #[serde(
        rename = "MaxContextTokens",
        alias = "max_context_tokens",
        default = "default_max_context_tokens"
    )]
    pub max_context_tokens: usize,
    /// 单次 run 累计允许消耗的 token（输入 + 输出 + 缓存命中）；默认 200k。
    #[serde(rename = "MaxRunTokens", alias = "max_run_tokens", default = "default_max_run_tokens")]
    pub max_run_tokens: usize,
    /// 单次 run 的费用上限（美元）；`None` 表示不启用费用闸门。
    #[serde(rename = "MaxRunCostUsd", alias = "max_run_cost_usd", default)]
    pub max_run_cost_usd: Option<f64>,
}

impl Default for AiBudgetConfig {
    fn default() -> Self {
        Self {
            context_tier: default_context_tier(),
            max_context_tokens: default_max_context_tokens(),
            max_run_tokens: default_max_run_tokens(),
            // 费用闸门默认关闭：不同供应商单价差异大，贸然设上限会莫名中断任务。
            max_run_cost_usd: None,
        }
    }
}

impl AiBudgetConfig {
    /// 从一份完整的 `AiConfig` 摘出预算四项，供界面回显。
    #[must_use]
    pub fn from_ai(ai: &AiConfig) -> Self {
        Self {
            context_tier: ai.context_tier.clone(),
            max_context_tokens: ai.max_context_tokens,
            max_run_tokens: ai.max_run_tokens,
            max_run_cost_usd: ai.max_run_cost_usd,
        }
    }

    /// 把预算四项写进 `AiConfig`；启动时用 DB 值覆盖 profile 里的旧值。
    pub fn apply_to(&self, ai: &mut AiConfig) {
        ai.context_tier = self.context_tier.clone();
        ai.max_context_tokens = self.max_context_tokens;
        ai.max_run_tokens = self.max_run_tokens;
        ai.max_run_cost_usd = self.max_run_cost_usd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认值与 `AiConfig::from_providers` 造出来的底一致，避免两条路径漂移。
    #[test]
    fn default_matches_ai_config_baseline() {
        let baseline = AiConfig::from_providers(Vec::new(), String::new());
        assert_eq!(AiBudgetConfig::default(), AiBudgetConfig::from_ai(&baseline));
    }

    /// 写回后再摘出来必须一模一样（含费用为 None 的情况）。
    #[test]
    fn apply_and_from_ai_roundtrip() {
        let budget = AiBudgetConfig {
            context_tier: "deep".to_owned(),
            max_context_tokens: 512_000,
            max_run_tokens: 300_000,
            max_run_cost_usd: Some(1.25),
        };
        let mut ai = AiConfig::from_providers(Vec::new(), String::new());
        budget.apply_to(&mut ai);
        assert_eq!(AiBudgetConfig::from_ai(&ai), budget);

        let mut unlimited = budget.clone();
        unlimited.max_run_cost_usd = None;
        unlimited.apply_to(&mut ai);
        assert_eq!(AiBudgetConfig::from_ai(&ai).max_run_cost_usd, None);
    }
}
