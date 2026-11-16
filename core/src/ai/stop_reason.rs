//! run 停止原因（M2 `.14`）。
//!
//! 状态（`RunStatus`）回答“结果如何”，停止原因回答“为什么停”。两者分开，
//! 前端既能按状态渲染按钮，又能按停止原因提示调参，不必为每种原因加状态。

use serde::{Deserialize, Serialize};

/// 一次 run 的停止原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// 模型主动给出最终答复，正常收尾。
    Completed,
    /// 达到最大模型轮次（单轮循环的 `max_rounds` 护栏）。
    MaxTurns,
    /// 达到 run 总 token 预算（输入 + 输出）。
    MaxTokens,
    /// 达到 run 墙钟超时。
    MaxWallclock,
    /// 检测到连续重复调用，判定为死循环。
    LoopDetected,
    /// provider 调用失败（网络、鉴权、上游 5xx）。
    ProviderError,
    /// 操作员取消或进程中断。
    Cancelled,
    /// 危险动作未获确认或确认超时。
    ConfirmDenied,
    /// 上下文 token、运行 token 或费用上限任一被触发。
    ///
    /// 与 `MaxTokens` 的区别：`MaxTokens` 是历史编码，只为已落库的旧 run 保留解析能力；
    /// 新 run 的预算类停止统一使用本变体。
    BudgetExhausted,
    /// 工具等待结果超时（截图、loot 拉取这类需要目标侧回包的调用）。
    ///
    /// 与普通工具失败的区别：普通失败可以换参数重试；超时说明目标侧根本没有
    /// 在出结果，模型继续换命令只会把预算烧在注定失败的等待上，因此本轮直接终止。
    ToolTimeout,
}

impl StopReason {
    /// 稳定的字符串编码，供 REST / master 直接透传。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::MaxTurns => "max_turns",
            Self::MaxTokens => "max_tokens",
            Self::MaxWallclock => "max_wallclock",
            Self::LoopDetected => "loop_detected",
            Self::ProviderError => "provider_error",
            Self::Cancelled => "cancelled",
            Self::ConfirmDenied => "confirm_denied",
            Self::BudgetExhausted => "budget_exhausted",
            Self::ToolTimeout => "tool_timeout",
        }
    }

    /// 从持久化编码解析；未知值返回 `None`，由调用方决定降级方式。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "completed" => Some(Self::Completed),
            "max_turns" => Some(Self::MaxTurns),
            "max_tokens" => Some(Self::MaxTokens),
            "max_wallclock" => Some(Self::MaxWallclock),
            "loop_detected" => Some(Self::LoopDetected),
            "provider_error" => Some(Self::ProviderError),
            "cancelled" => Some(Self::Cancelled),
            "confirm_denied" => Some(Self::ConfirmDenied),
            "budget_exhausted" => Some(Self::BudgetExhausted),
            "tool_timeout" => Some(Self::ToolTimeout),
            _ => None,
        }
    }

    /// 是否属于“被护栏拦下”，前端可据此提示调参。
    #[must_use]
    pub const fn is_guard_hit(self) -> bool {
        matches!(
            self,
            Self::MaxTurns
                | Self::MaxTokens
                | Self::MaxWallclock
                | Self::LoopDetected
                | Self::BudgetExhausted
                // 超时同样是护栏：它拦下的是“换个命令继续等”的空转。
                | Self::ToolTimeout
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个变体都有稳定且互不相同的编码。
    #[test]
    fn codes_are_unique() {
        let all = [
            StopReason::Completed,
            StopReason::MaxTurns,
            StopReason::MaxTokens,
            StopReason::MaxWallclock,
            StopReason::LoopDetected,
            StopReason::ProviderError,
            StopReason::Cancelled,
            StopReason::ConfirmDenied,
            StopReason::BudgetExhausted,
            StopReason::ToolTimeout,
        ];
        let mut codes: Vec<&str> = all.iter().map(|reason| reason.as_str()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
        assert!(StopReason::MaxTokens.is_guard_hit());
        assert!(StopReason::ToolTimeout.is_guard_hit());
        assert_eq!(StopReason::parse("tool_timeout"), Some(StopReason::ToolTimeout));
        assert!(!StopReason::Completed.is_guard_hit());
    }
}
