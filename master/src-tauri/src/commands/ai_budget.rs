//! AI 预算设置的 JSON 编解码与入参校验。
//!
//! 四项预算（默认档位 / 上下文窗口上限 / 单轮 token / 单轮费用）存在 DB 设置表
//! `ts_settings`，由 `ai_settings_get` / `ai_settings_set` 读出与写入；真正的
//! 持久化在 `core/src/database/ai_budget_settings.rs`。本文件只做 camelCase
//! 转换与校验，不碰数据库，也不缓存任何状态。

use red_cell_common::config::AiBudgetConfig;
use serde_json::{Value, json};
use smartlink_core::ai::BudgetTier;

/// 允许的上下文档位展示列表；校验直接复用 `smartlink_core::ai::BudgetTier::parse`。
pub(super) const BUDGET_TIERS: [&str; 3] =
    [BudgetTier::Standard.as_str(), BudgetTier::Extended.as_str(), BudgetTier::Deep.as_str()];

/// 预算四项 → 前端 camelCase JSON。
pub(super) fn budget_to_json(budget: &AiBudgetConfig) -> Value {
    json!({
        "contextTier": budget.context_tier,
        "maxContextTokens": budget.max_context_tokens,
        "maxRunTokens": budget.max_run_tokens,
        "maxRunCostUsd": budget.max_run_cost_usd,
    })
}

/// 解析前端提交的预算对象。
///
/// 口径：
/// - 整个 `budget` 缺失（旧前端只传供应商）直接返回 `fallback`，不写库；
/// - 单项缺失或为 `null` 时沿用 `fallback`，避免旧界面一保存就把预算冲成默认值；
/// - 档位必须是白名单之一；两个 token 上限必须是大于 0 的整数；
/// - 费用 `null` 表示不限；填了就必须是有限且不小于 0 的数字。
pub(super) fn parse_budget(
    value: Option<&Value>,
    fallback: &AiBudgetConfig,
) -> Result<AiBudgetConfig, String> {
    let Some(value) = value else {
        return Ok(fallback.clone());
    };
    let map =
        value.as_object().ok_or_else(|| "INVALID_ARGS: budget 必须是 JSON 对象".to_owned())?;

    let context_tier = match map.get("contextTier") {
        None => fallback.context_tier.clone(),
        Some(raw) => {
            let tier = raw.as_str().map(str::trim).map(str::to_ascii_lowercase).unwrap_or_default();
            let Some(parsed) = BudgetTier::parse(&tier) else {
                return Err(format!("INVALID_ARGS: 上下文档位必须是 {}", BUDGET_TIERS.join(" / ")));
            };
            parsed.as_str().to_owned()
        }
    };

    Ok(AiBudgetConfig {
        context_tier,
        max_context_tokens: token_limit(
            map.get("maxContextTokens"),
            "maxContextTokens",
            fallback.max_context_tokens,
        )?,
        max_run_tokens: token_limit(
            map.get("maxRunTokens"),
            "maxRunTokens",
            fallback.max_run_tokens,
        )?,
        max_run_cost_usd: cost_limit(map.get("maxRunCostUsd"), fallback.max_run_cost_usd)?,
    })
}

/// token 上限字段：缺失 / null 回落，其余必须是大于 0 的整数。
fn token_limit(value: Option<&Value>, field: &str, fallback: usize) -> Result<usize, String> {
    let Some(raw) = value else {
        return Ok(fallback);
    };
    if raw.is_null() {
        return Ok(fallback);
    }
    raw.as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .filter(|number| *number > 0)
        .ok_or_else(|| format!("INVALID_ARGS: {field} 必须是大于 0 的整数"))
}

/// 费用上限字段：缺失回落，null 表示不限，其余必须是有限非负数。
fn cost_limit(value: Option<&Value>, fallback: Option<f64>) -> Result<Option<f64>, String> {
    let Some(raw) = value else {
        return Ok(fallback);
    };
    if raw.is_null() {
        return Ok(None);
    }
    raw.as_f64()
        .filter(|number| number.is_finite() && *number >= 0.0)
        .map(Some)
        .ok_or_else(|| "INVALID_ARGS: maxRunCostUsd 必须是不小于 0 的数字，留空表示不限".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 合法入参应逐字段解析出来，未提交的字段不动。
    #[test]
    fn parses_valid_budget() {
        let payload = json!({
            "contextTier": "Deep",
            "maxContextTokens": 512000,
            "maxRunTokens": 300000,
            "maxRunCostUsd": 1.5,
        });
        let parsed = parse_budget(Some(&payload), &AiBudgetConfig::default()).expect("应能解析");
        assert_eq!(parsed.context_tier, "deep", "档位大小写应归一");
        assert_eq!(parsed.max_context_tokens, 512_000);
        assert_eq!(parsed.max_run_tokens, 300_000);
        assert_eq!(parsed.max_run_cost_usd, Some(1.5));
    }

    /// 未知档位必须拒绝：运行期会静默回落 standard，用户会以为设置没生效。
    #[test]
    fn rejects_unknown_tier() {
        let payload = json!({ "contextTier": "fast" });
        let error =
            parse_budget(Some(&payload), &AiBudgetConfig::default()).expect_err("未知档位应被拒绝");
        assert!(error.contains("standard"), "错误信息应列出允许值：{error}");
    }

    /// token 上限为 0 没有意义，会立刻触发预算闸门。
    #[test]
    fn rejects_zero_token_limit() {
        let payload = json!({ "maxRunTokens": 0 });
        let error =
            parse_budget(Some(&payload), &AiBudgetConfig::default()).expect_err("0 应被拒绝");
        assert!(error.contains("maxRunTokens"), "错误信息应点名字段：{error}");
    }

    /// 负费用会让费用闸门永远触发，必须拒绝。
    #[test]
    fn rejects_negative_cost() {
        let payload = json!({ "maxRunCostUsd": -0.01 });
        assert!(parse_budget(Some(&payload), &AiBudgetConfig::default()).is_err());
    }

    /// 缺字段时回落 fallback；费用显式 null 表示不限。
    #[test]
    fn missing_fields_fall_back() {
        let fallback = AiBudgetConfig {
            context_tier: "extended".to_owned(),
            max_context_tokens: 400_000,
            max_run_tokens: 250_000,
            max_run_cost_usd: Some(2.0),
        };
        let parsed =
            parse_budget(Some(&json!({ "maxRunCostUsd": null })), &fallback).expect("应能解析");
        assert_eq!(parsed.context_tier, "extended");
        assert_eq!(parsed.max_context_tokens, 400_000);
        assert_eq!(parsed.max_run_tokens, 250_000);
        assert_eq!(parsed.max_run_cost_usd, None);
    }
}
