//! run 状态机（M3 `.18`）。
//!
//! 依据 `docs/AI-OPERATOR-PLAN.md` §7.1：状态跃迁必须显式声明并拒绝非法边。
//! 没有显式转移表时，崩溃恢复、事件续传和前端按钮可用性都只能靠猜。
//!
//! 状态图（终态不可再跃迁）：
//!
//! ```text
//! queued ──► running ──► awaiting_approval ──► running
//!              │  ▲                                │
//!              │  └────────────────────────────────┘
//!              ├──► suspended ──► running
//!              └──► completed / failed / cancelled
//! ```
//!
//! `suspended` 用于“进程重启时发现 run 未结束”：它保留继续执行的可能，
//! 但不会自动重放任何写操作（重放在 `.20` 里按幂等键处理）。

use std::fmt;

use serde::{Deserialize, Serialize};

/// run 状态。
///
/// 序列化值为 snake_case；旧值 `waiting_confirm` 与 `done` 通过
/// `#[serde(alias)]` 保持可反序列化，升级前的数据库和前端缓存不会读失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// 已受理、尚未开始调用模型。
    Queued,
    /// 正在调用模型或执行工具。
    Running,
    /// 命中危险动作，等待人工确认。
    #[serde(alias = "waiting_confirm")]
    AwaitingApproval,
    /// 进程重启或主动挂起；可以恢复到 running，但不会自动重放写操作。
    Suspended,
    /// 正常结束。
    #[serde(alias = "done")]
    Completed,
    /// 失败结束。
    Failed,
    /// 用户取消或确认超时。
    Cancelled,
}

impl RunStatus {
    /// 稳定的字符串编码，供日志、SQL 与 REST 直接使用。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Suspended => "suspended",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// 是否已经结束；终态不再接受任何跃迁。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    /// 是否还需要后台推进（非终态）。
    #[must_use]
    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }

    /// 从数据库文本解析；未知值返回 `None`，由调用方决定降级方式。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "awaiting_approval" | "waiting_approval" | "waiting_confirm" => {
                Some(Self::AwaitingApproval)
            }
            "suspended" => Some(Self::Suspended),
            "completed" | "done" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 非法状态跃迁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionError {
    /// 跃迁前的状态。
    pub from: RunStatus,
    /// 被拒绝的目标状态。
    pub to: RunStatus,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "非法状态跃迁：{} -> {}", self.from, self.to)
    }
}

impl std::error::Error for TransitionError {}

/// 校验并执行一次状态跃迁。
///
/// # Errors
///
/// 目标状态不在当前状态的出边集合里时返回 [`TransitionError`]。
pub fn transition(from: RunStatus, to: RunStatus) -> Result<RunStatus, TransitionError> {
    use RunStatus::{AwaitingApproval, Cancelled, Completed, Failed, Queued, Running, Suspended};

    // 合法边逐条列出，任何新增状态都必须在这里显式补边，避免“看见能跳就跳”。
    let allowed = matches!(
        (from, to),
        (Queued, Running)
            | (Queued, Cancelled)
            | (Running, AwaitingApproval)
            | (Running, Suspended)
            | (Running, Completed)
            | (Running, Failed)
            | (Running, Cancelled)
            | (AwaitingApproval, Running)
            | (AwaitingApproval, Failed)
            | (AwaitingApproval, Cancelled)
            | (Suspended, Running)
            | (Suspended, Failed)
            | (Suspended, Cancelled)
    );

    if allowed { Ok(to) } else { Err(TransitionError { from, to }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 七态全量遍历，逐个断言合法边集合；新增状态会立刻在这里暴露缺口。
    #[test]
    fn transition_table_is_explicit() {
        let all = [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::AwaitingApproval,
            RunStatus::Suspended,
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ];

        // 合法边用编号写死，测试与实现分开描述，避免复制粘贴同一张表。
        let allowed: [(RunStatus, RunStatus); 13] = [
            (RunStatus::Queued, RunStatus::Running),
            (RunStatus::Queued, RunStatus::Cancelled),
            (RunStatus::Running, RunStatus::AwaitingApproval),
            (RunStatus::Running, RunStatus::Suspended),
            (RunStatus::Running, RunStatus::Completed),
            (RunStatus::Running, RunStatus::Failed),
            (RunStatus::Running, RunStatus::Cancelled),
            (RunStatus::AwaitingApproval, RunStatus::Running),
            (RunStatus::AwaitingApproval, RunStatus::Failed),
            (RunStatus::AwaitingApproval, RunStatus::Cancelled),
            (RunStatus::Suspended, RunStatus::Running),
            (RunStatus::Suspended, RunStatus::Failed),
            (RunStatus::Suspended, RunStatus::Cancelled),
        ];

        let mut legal_count = 0_usize;
        for from in all {
            for to in all {
                let expected = allowed.contains(&(from, to));
                let result = transition(from, to);
                assert_eq!(result.is_ok(), expected, "转移断言失败：{from} -> {to}");
                if expected {
                    legal_count += 1;
                    assert_eq!(result.expect("合法边必须成功"), to);
                } else {
                    let error = result.expect_err("非法边必须失败");
                    assert_eq!(error.from, from);
                    assert_eq!(error.to, to);
                }
            }
        }
        assert_eq!(legal_count, allowed.len(), "合法边数量必须与表一致");
        assert_eq!(all.len() * all.len(), 49, "必须是完整 7x7 遍历");
    }

    /// 终态没有出边，任何方向都应被拒绝。
    #[test]
    fn terminal_states_are_sinks() {
        let all = [
            RunStatus::Queued,
            RunStatus::Running,
            RunStatus::AwaitingApproval,
            RunStatus::Suspended,
            RunStatus::Completed,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ];
        for terminal in [RunStatus::Completed, RunStatus::Failed, RunStatus::Cancelled] {
            assert!(terminal.is_terminal());
            assert!(!terminal.is_active());
            for target in all {
                assert!(
                    transition(terminal, target).is_err(),
                    "{terminal} 是终态，不应允许跃迁到 {target}"
                );
            }
        }
    }

    /// 旧编码（done / waiting_confirm）必须还能反序列化，避免旧库与旧前端读失败。
    #[test]
    fn legacy_codes_still_deserialize() {
        assert_eq!(
            serde_json::from_str::<RunStatus>("\"done\"").expect("done 应可读"),
            RunStatus::Completed
        );
        assert_eq!(
            serde_json::from_str::<RunStatus>("\"waiting_confirm\"")
                .expect("waiting_confirm 应可读"),
            RunStatus::AwaitingApproval
        );
        assert_eq!(serde_json::to_string(&RunStatus::Completed).expect("应可写"), "\"completed\"");
        assert_eq!(RunStatus::parse("waiting_approval"), Some(RunStatus::AwaitingApproval));
        assert_eq!(RunStatus::parse("bogus"), None);
    }
}
