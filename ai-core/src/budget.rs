//! 上下文预算与 token 估算。
//!
//! 设计借鉴 claw-code 的 `runtime/src/usage.rs` 与 `runtime/src/compact.rs`：
//! - 这里只做**保守估算**，不假装自己是精确 tokenizer；
//! - 中文按 1 字符约 1 token，ASCII 按 4 字符约 1 token；
//! - 预算判断 fail-closed：达到上限就视为需要压缩或停止，而不是赌模型还能接。
//!
//! 来源：<https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。

use serde::{Deserialize, Serialize};

/// 默认上下文窗口：10 万 token，与 claw-code 自动压缩阈值保持一致。
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: usize = 100_000;
/// 默认给模型输出预留的 token，避免输入把窗口吃满后无法生成。
pub const DEFAULT_RESERVE_OUTPUT_TOKENS: usize = 8_000;
/// 单条工具结果允许进入上下文的默认上限。
pub const DEFAULT_MAX_TOOL_RESULT_TOKENS: usize = 4_000;
/// ASCII 文本每 token 的近似字符数。
pub const ASCII_CHARS_PER_TOKEN: usize = 4;
/// 中日韩字符按 1 字符 1 token 估算，故意偏保守。
pub const CJK_CHARS_PER_TOKEN: usize = 1;
/// 每条消息的协议开销：角色、分隔符、工具字段等。
pub const MESSAGE_OVERHEAD_TOKENS: usize = 4;
/// 使用率达到该百分比时进入“接近上限”状态。
pub const NEAR_LIMIT_PERCENT: u64 = 80;
/// 标准档输入上限：128k token，日常单目标调查的默认档位。
pub const STANDARD_CONTEXT_LIMIT_TOKENS: usize = 128_000;
/// 扩展档输入上限：400k token，大结果汇总与跨目标对比时使用。
pub const EXTENDED_CONTEXT_LIMIT_TOKENS: usize = 400_000;
/// 深读档输入上限：1M token；只在本次 start 显式声明启用深读档且通过费用预检时使用（费用保护，不是审批）。
pub const DEEP_CONTEXT_LIMIT_TOKENS: usize = 1_000_000;
/// 预算安全余量：为 token 估算误差与协议头预留的固定缓冲。
pub const CONTEXT_SAFETY_MARGIN_TOKENS: usize = 4_000;
/// 一百万 token 对应的计价单位。
const TOKENS_PER_MILLION: f64 = 1_000_000.0;

/// 一段对话累计的 token 用量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// 未被缓存命中的输入 token。
    pub input_tokens: u32,
    /// 模型生成的输出 token。
    pub output_tokens: u32,
    /// 命中缓存的输入 token。
    pub cached_input_tokens: u32,
}

impl TokenUsage {
    /// 三类 token 的合计，使用饱和加法避免异常值回绕。
    #[must_use]
    pub const fn total_tokens(self) -> u32 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cached_input_tokens)
    }

    /// 把另一次调用的用量累加到当前统计。
    pub fn record(&mut self, delta: TokenUsage) {
        self.input_tokens = self.input_tokens.saturating_add(delta.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(delta.output_tokens);
        self.cached_input_tokens =
            self.cached_input_tokens.saturating_add(delta.cached_input_tokens);
    }

    /// 按“每百万 token 单价”估算成本。
    ///
    /// 单价由调用方传入，不在库里写死模型价格表：模型价格会变，
    /// 硬编码的价格表很快就会变成误导性数据。
    #[must_use]
    pub fn estimate_cost(self, pricing: Pricing) -> CostEstimate {
        CostEstimate {
            input_cost_usd: cost_for_tokens(self.input_tokens, pricing.input_per_million),
            output_cost_usd: cost_for_tokens(self.output_tokens, pricing.output_per_million),
            cached_input_cost_usd: cost_for_tokens(
                self.cached_input_tokens,
                pricing.cached_input_per_million,
            ),
        }
    }
}

/// 调用方提供的每百万 token 单价，单位美元。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pricing {
    /// 普通输入 token 单价。
    pub input_per_million: f64,
    /// 输出 token 单价。
    pub output_per_million: f64,
    /// 缓存命中输入 token 单价。
    pub cached_input_per_million: f64,
}

impl Pricing {
    /// 构造一份完整单价；未知档位请显式传 0，而不是猜一个价格。
    #[must_use]
    pub const fn new(
        input_per_million: f64,
        output_per_million: f64,
        cached_input_per_million: f64,
    ) -> Self {
        Self { input_per_million, output_per_million, cached_input_per_million }
    }
}

/// 按单价拆分后的成本估算。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostEstimate {
    /// 普通输入成本，单位美元。
    pub input_cost_usd: f64,
    /// 输出成本，单位美元。
    pub output_cost_usd: f64,
    /// 缓存命中输入成本，单位美元。
    pub cached_input_cost_usd: f64,
}

impl CostEstimate {
    /// 三项成本合计。
    #[must_use]
    pub fn total_cost_usd(self) -> f64 {
        self.input_cost_usd + self.output_cost_usd + self.cached_input_cost_usd
    }
}

/// 预算状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetStatus {
    /// 还有充足余量。
    Ok,
    /// 已达到接近上限阈值，应优先压缩或缩短输出。
    NearLimit,
    /// 已达到或超过输入预算，必须停止扩张上下文。
    Exceeded,
}

impl BudgetStatus {
    /// 协议/日志里的稳定字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NearLimit => "near_limit",
            Self::Exceeded => "exceeded",
        }
    }
}

/// 长上下文三档预算。
///
/// 档位只决定“输入上限”这一个维度；模型真实窗口、输出预留与安全余量
/// 由 [`effective_input_budget`] 统一合算，避免把 1M 当成所有模型都支持。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetTier {
    /// 标准档：128k 输入上限，日常远程管理操作的默认档。
    #[default]
    Standard,
    /// 扩展档：400k 输入上限，大结果汇总或跨目标对比时使用。
    Extended,
    /// 深读档：1M 输入上限；由本次 start 显式声明启用并做费用预检（费用保护，不是审批）。
    Deep,
}

impl BudgetTier {
    /// 协议/日志里的稳定字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Extended => "extended",
            Self::Deep => "deep",
        }
    }

    /// 从配置或请求字符串解析；未知值返回 `None`，由调用方给出明确错误。
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "standard" => Some(Self::Standard),
            "extended" => Some(Self::Extended),
            "deep" => Some(Self::Deep),
            _ => None,
        }
    }

    /// 该档位的输入上限（尚未扣除输出预留与安全余量）。
    #[must_use]
    pub const fn input_limit_tokens(self) -> usize {
        match self {
            Self::Standard => STANDARD_CONTEXT_LIMIT_TOKENS,
            Self::Extended => EXTENDED_CONTEXT_LIMIT_TOKENS,
            Self::Deep => DEEP_CONTEXT_LIMIT_TOKENS,
        }
    }
}

/// 计算某档位在给定模型窗口下的有效输入预算。
///
/// 口径：`min(档位上限, 模型真实窗口) - 输出预留 - 安全余量`。
/// 全部使用饱和减法，结果永远非负；模型窗口更小时以模型窗口为准，
/// 绝不把“配置写了 1M”当成模型真的能接收 1M。
#[must_use]
pub fn effective_input_budget(
    tier: BudgetTier,
    model_window_tokens: usize,
    output_reserve_tokens: usize,
) -> usize {
    tier.input_limit_tokens()
        .min(model_window_tokens)
        .saturating_sub(output_reserve_tokens)
        .saturating_sub(CONTEXT_SAFETY_MARGIN_TOKENS)
}

/// 上下文预算配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    /// 模型允许的完整上下文窗口。
    pub context_window_tokens: usize,
    /// 必须给输出保留的 token。
    pub reserve_output_tokens: usize,
    /// 单条工具结果允许占用的 token。
    pub max_tool_result_tokens: usize,
}

impl Default for ContextBudget {
    fn default() -> Self {
        Self {
            context_window_tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
            reserve_output_tokens: DEFAULT_RESERVE_OUTPUT_TOKENS,
            max_tool_result_tokens: DEFAULT_MAX_TOOL_RESULT_TOKENS,
        }
    }
}

impl ContextBudget {
    /// 输入侧实际可用的 token 数。
    #[must_use]
    pub fn input_budget_tokens(self) -> usize {
        self.context_window_tokens.saturating_sub(self.reserve_output_tokens)
    }

    /// 剩余输入预算，永不为负。
    #[must_use]
    pub fn remaining_tokens(self, used_tokens: usize) -> usize {
        self.input_budget_tokens().saturating_sub(used_tokens)
    }

    /// 已使用百分比；总预算为 0 时按 100% 处理。
    #[must_use]
    pub fn used_percent(self, used_tokens: usize) -> u64 {
        let budget = self.input_budget_tokens();
        if budget == 0 {
            return 100;
        }
        let used = used_tokens.min(budget);
        // 先转 u64 再乘 100，避免 usize 在 32 位平台上溢出。
        (used as u64).saturating_mul(100) / (budget as u64)
    }

    /// 当前预算状态；达到边界一律按 Exceeded 处理。
    #[must_use]
    pub fn status(self, used_tokens: usize) -> BudgetStatus {
        if used_tokens >= self.input_budget_tokens() {
            BudgetStatus::Exceeded
        } else if self.used_percent(used_tokens) >= NEAR_LIMIT_PERCENT {
            BudgetStatus::NearLimit
        } else {
            BudgetStatus::Ok
        }
    }

    /// 单条工具结果是否还能完整放入上下文。
    #[must_use]
    pub fn allows_tool_result(self, tokens: usize) -> bool {
        tokens <= self.max_tool_result_tokens
    }
}

/// 估算一段纯文本的 token 数。
///
/// 这是启发式：CJK 字符按 1 token，其他字符按 4 字符 1 token。
/// 对中文场景来说这是偏保守的估计，宁可早一点压缩，也不要把请求撑爆。
#[must_use]
pub fn estimate_text_tokens(text: &str) -> usize {
    let mut cjk_chars = 0usize;
    let mut other_chars = 0usize;
    for character in text.chars() {
        if is_cjk(character) {
            cjk_chars += 1;
        } else {
            other_chars += 1;
        }
    }
    cjk_chars.div_ceil(CJK_CHARS_PER_TOKEN) + other_chars.div_ceil(ASCII_CHARS_PER_TOKEN)
}

/// 估算单条消息的 token 数：正文 + 固定协议开销。
#[must_use]
pub fn estimate_message_tokens(text: &str) -> usize {
    estimate_text_tokens(text).saturating_add(MESSAGE_OVERHEAD_TOKENS)
}

/// CJK 字符区间。
///
/// 每个区间末尾都注释了覆盖范围，避免把“看起来像魔法数字”的边界弄丢。
const CJK_RANGES: &[(char, char)] = &[
    ('\u{3000}', '\u{303F}'), // CJK 标点
    ('\u{3400}', '\u{4DBF}'), // 扩展 A
    ('\u{4E00}', '\u{9FFF}'), // 基本区
    ('\u{F900}', '\u{FAFF}'), // 兼容表意文字
    ('\u{FF00}', '\u{FFEF}'), // 全角字符
    ('\u{3040}', '\u{30FF}'), // 日文假名
    ('\u{AC00}', '\u{D7AF}'), // 韩文音节
];

/// 判断字符是否属于 CJK 范围。
fn is_cjk(character: char) -> bool {
    CJK_RANGES.iter().any(|(start, end)| (*start..=*end).contains(&character))
}

/// 按每百万 token 单价计算成本。
fn cost_for_tokens(tokens: u32, per_million: f64) -> f64 {
    f64::from(tokens) * per_million / TOKENS_PER_MILLION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_uses_four_chars_per_token() {
        let text = "a".repeat(400);
        assert_eq!(estimate_text_tokens(&text), 100);
    }

    #[test]
    fn cjk_uses_one_token_per_character() {
        let text = "中".repeat(100);
        assert_eq!(estimate_text_tokens(&text), 100);
    }

    #[test]
    fn mixed_text_adds_both_estimates() {
        let text = format!("{}{}", "中".repeat(10), "a".repeat(8));
        assert_eq!(estimate_text_tokens(&text), 12);
    }

    #[test]
    fn budget_status_moves_from_ok_to_near_limit_to_exceeded() {
        let budget = ContextBudget {
            context_window_tokens: 100,
            reserve_output_tokens: 20,
            max_tool_result_tokens: 10,
        };
        assert_eq!(budget.input_budget_tokens(), 80);
        assert_eq!(budget.status(10), BudgetStatus::Ok);
        assert_eq!(budget.status(64), BudgetStatus::NearLimit);
        assert_eq!(budget.status(80), BudgetStatus::Exceeded);
        assert_eq!(budget.status(999), BudgetStatus::Exceeded);
    }

    #[test]
    fn remaining_tokens_saturates_at_zero() {
        let budget = ContextBudget {
            context_window_tokens: 100,
            reserve_output_tokens: 20,
            max_tool_result_tokens: 10,
        };
        assert_eq!(budget.remaining_tokens(10), 70);
        assert_eq!(budget.remaining_tokens(999), 0);
    }

    #[test]
    fn tier_limits_match_documented_budgets() {
        assert_eq!(BudgetTier::Standard.input_limit_tokens(), 128_000);
        assert_eq!(BudgetTier::Extended.input_limit_tokens(), 400_000);
        assert_eq!(BudgetTier::Deep.input_limit_tokens(), 1_000_000);
    }

    #[test]
    fn default_tier_is_standard() {
        assert_eq!(BudgetTier::default(), BudgetTier::Standard);
    }

    #[test]
    fn tier_parse_round_trips_and_rejects_unknown() {
        for tier in [BudgetTier::Standard, BudgetTier::Extended, BudgetTier::Deep] {
            assert_eq!(BudgetTier::parse(tier.as_str()), Some(tier));
        }
        assert_eq!(BudgetTier::parse(" DEEP "), Some(BudgetTier::Deep));
        assert_eq!(BudgetTier::parse("huge"), None);
    }

    #[test]
    fn effective_budget_uses_smaller_model_window() {
        // 模型窗口只有 200k 时，deep 档也不能超过 200k。
        let budget = effective_input_budget(BudgetTier::Deep, 200_000, 8_000);
        assert_eq!(budget, 200_000 - 8_000 - CONTEXT_SAFETY_MARGIN_TOKENS);

        // 模型窗口大于档位上限时，按档位上限算。
        let budget = effective_input_budget(BudgetTier::Standard, 1_000_000, 8_000);
        assert_eq!(budget, 128_000 - 8_000 - CONTEXT_SAFETY_MARGIN_TOKENS);
    }

    #[test]
    fn effective_budget_saturates_at_zero() {
        let budget = effective_input_budget(BudgetTier::Standard, 10_000, 8_000);
        assert_eq!(budget, 0);
    }

    #[test]
    fn cost_estimate_splits_all_three_buckets() {
        let usage = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            cached_input_tokens: 250_000,
        };
        let cost = usage.estimate_cost(Pricing::new(2.0, 8.0, 1.0));
        assert!((cost.input_cost_usd - 2.0).abs() < f64::EPSILON);
        assert!((cost.output_cost_usd - 4.0).abs() < f64::EPSILON);
        assert!((cost.cached_input_cost_usd - 0.25).abs() < f64::EPSILON);
        assert!((cost.total_cost_usd() - 6.25).abs() < f64::EPSILON);
    }
}
