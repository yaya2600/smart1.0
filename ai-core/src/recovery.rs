//! 失败场景 → 恢复配方：自动只试一次，失败就升级给人。
//!
//! 借鉴 claw-code 的 `rust/crates/runtime/src/recovery_recipes.rs`
//! （`FailureScenario`、`recipe_for`、`attempt_recovery`、`RecoveryLedgerEntry`）：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 与上游的差异（都是刻意的）：
//! - 上游的场景围绕 git lane / trust prompt / worker 启动；这里换成 AI 操作员
//!   真实会遇到的 8 类失败（teamserver、鉴权、agent、超时、审批、上下文、MCP、模型）。
//!   不抄 git 分支场景，因为本项目没有自动改分支的能力，也不打算有；
//! - 上游用 `fail_at_step` 在库内模拟执行；这里改成调用方传入执行闭包，
//!   库本身不跑任何命令或网络请求，便于 CLI / MCP 各自接线与测试；
//! - 上游记录合成时间戳；这里显式递增 tick，测试可复现。
//!
//! 核心策略与上游一致：**只自动恢复一次**。第二次同样的失败必须交给人，
//! 否则“自动恢复”会变成无限重试，把真实故障掩盖成一直转圈。

use std::collections::HashMap;

use thiserror::Error;

/// 每个场景默认的自动恢复次数上限（上游同款：只试一次）。
pub const MAX_AUTOMATIC_ATTEMPTS: u32 = 1;

/// teamserver 不可达时的重试间隔（毫秒）。
pub const TEAMSERVER_RETRY_DELAY_MS: u64 = 2_000;
/// 工具超时后的重试间隔（毫秒）。
pub const TOOL_TIMEOUT_RETRY_DELAY_MS: u64 = 1_000;

/// 有已知恢复配方的失败场景。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailureScenario {
    /// teamserver 连不上（拒绝连接 / DNS / TLS 握手失败）。
    TeamserverUnreachable,
    /// 鉴权被拒（token 过期或权限不足）。
    AuthenticationRejected,
    /// 目标 agent 不在线（心跳丢失或已退出）。
    AgentUnreachable,
    /// 工具调用超时。
    ToolTimeout,
    /// 审批已过期或已被撤销。
    ApprovalExpired,
    /// 上下文超出预算。
    ContextOverflow,
    /// MCP 服务握手失败。
    McpHandshakeFailure,
    /// 模型服务失败（限流、5xx、连接断开）。
    ProviderFailure,
}

impl FailureScenario {
    /// 全部已知场景，供“状态总览”类界面遍历。
    pub const ALL: &'static [FailureScenario] = &[
        Self::TeamserverUnreachable,
        Self::AuthenticationRejected,
        Self::AgentUnreachable,
        Self::ToolTimeout,
        Self::ApprovalExpired,
        Self::ContextOverflow,
        Self::McpHandshakeFailure,
        Self::ProviderFailure,
    ];

    /// 稳定的短标识：用于日志、审计与 JSON 字段，不随界面文案变化。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TeamserverUnreachable => "teamserver_unreachable",
            Self::AuthenticationRejected => "authentication_rejected",
            Self::AgentUnreachable => "agent_unreachable",
            Self::ToolTimeout => "tool_timeout",
            Self::ApprovalExpired => "approval_expired",
            Self::ContextOverflow => "context_overflow",
            Self::McpHandshakeFailure => "mcp_handshake_failure",
            Self::ProviderFailure => "provider_failure",
        }
    }
}

/// 一条恢复步骤。
///
/// 这里只描述“做什么”，不携带执行结果；真正执行由调用方的闭包完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryStep {
    /// 等待指定毫秒后重试（调用方负责真正等待，库不做 sleep）。
    RetryAfter {
        /// 建议等待时长（毫秒）。
        delay_ms: u64,
    },
    /// 重新拉一次 agent 列表，确认目标是否真的离线。
    RequeryAgent,
    /// 重新压缩上下文后再发请求。
    RecompressContext,
    /// 重启 MCP 服务并重新握手。
    RestartMcpServer,
    /// 重新向操作员申请一次审批。
    RequestFreshApproval,
    /// 直接升级给人（例如鉴权被拒，自动重试只会重复失败）。
    EscalateToHuman {
        /// 给操作员看的原因。
        reason: String,
    },
}

impl RecoveryStep {
    /// 给日志/审计用的一句话描述。
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::RetryAfter { delay_ms } => format!("等待 {delay_ms}ms 后重试"),
            Self::RequeryAgent => "重新查询 agent 状态".to_string(),
            Self::RecompressContext => "重新压缩上下文".to_string(),
            Self::RestartMcpServer => "重启 MCP 服务并重新握手".to_string(),
            Self::RequestFreshApproval => "重新申请审批".to_string(),
            Self::EscalateToHuman { reason } => format!("升级人工：{reason}"),
        }
    }
}

/// 自动恢复用尽后，调用方应采取的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationPolicy {
    /// 通知操作员，并停止这条路径。
    AlertHuman,
    /// 直接中止当前任务，不继续尝试。
    Abort,
    /// 记录失败但继续执行后续独立步骤（例如多目标批量里的其它目标）。
    LogAndContinue,
}

/// 一个场景的恢复配方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRecipe {
    /// 该配方对应的失败场景。
    pub scenario: FailureScenario,
    /// 按顺序执行的步骤；全部成功才算自动恢复成功。
    pub steps: Vec<RecoveryStep>,
    /// 自动尝试次数上限；0 表示不自动尝试，直接人工处理。
    pub max_attempts: u32,
    /// 尝试用尽或步骤失败后的升级动作。
    pub escalation_policy: EscalationPolicy,
}

/// 单个步骤的执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepStatus {
    /// 这一步成功。
    Succeeded,
    /// 这一步失败，`detail` 是给日志与操作员看的原因。
    Failed {
        /// 失败原因（原始错误文本，不要在这里拼建议）。
        detail: String,
    },
}

impl StepStatus {
    /// 是否成功，便于调用方写 `if` 时少一次 match。
    #[must_use]
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Succeeded)
    }
}

/// 一次恢复尝试的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// 全部步骤成功。
    Recovered {
        /// 实际执行的步骤数。
        steps_taken: usize,
    },
    /// 某一步失败，按策略升级。
    Escalated {
        /// 失败前已成功的步骤数。
        completed: usize,
        /// 还剩多少步没执行（含失败那一步）。
        remaining: usize,
        /// 配方声明的升级动作。
        policy: EscalationPolicy,
        /// 失败原因。
        detail: String,
    },
    /// 该场景的自动次数已用尽（或本来就不自动恢复），未执行任何步骤。
    AlreadyExhausted {
        /// 给操作员看的原因。
        reason: String,
    },
}

/// 某个场景当前的恢复状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptState {
    /// 还没尝试过。
    NotAttempted,
    /// 最近一次尝试成功。
    Recovered,
    /// 最近一次尝试失败，需要人工介入。
    Escalating,
    /// 自动次数已用尽。
    Exhausted,
}

/// 一条恢复记录（按发生顺序追加，tick 单调递增）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRecord {
    /// 单调递增的序号，从 1 开始；用于稳定排序与去重。
    pub tick: u64,
    /// 失败场景。
    pub scenario: FailureScenario,
    /// 这是该场景的第几次尝试（1 起算）。
    pub attempt: u32,
    /// 本次尝试的结果。
    pub outcome: RecoveryOutcome,
}

/// 某场景的紧凑状态投影，供界面/CLI 一次性展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryStatus {
    /// 失败场景。
    pub scenario: FailureScenario,
    /// 是否已经尝试过自动恢复。
    pub attempted: bool,
    /// 已尝试次数。
    pub attempts: u32,
    /// 配方允许的自动次数上限。
    pub max_attempts: u32,
    /// 剩余可自动尝试次数。
    pub attempts_remaining: u32,
    /// 当前状态。
    pub state: AttemptState,
}

/// 恢复账本：按场景记次数与状态，并保留结构化记录。
///
/// 账本由调用方持有（CLI 一个进程一份、MCP 会话一份），库内不做全局单例，
/// 避免测试之间互相污染。
#[derive(Debug, Clone, Default)]
pub struct RecoveryLedger {
    /// 每个场景已尝试的自动恢复次数。
    attempts: HashMap<FailureScenario, u32>,
    /// 每个场景最近一次的状态。
    states: HashMap<FailureScenario, AttemptState>,
    /// 全部恢复记录，按发生顺序。
    records: Vec<RecoveryRecord>,
    /// 记录序号计数器。
    tick: u64,
}

impl RecoveryLedger {
    /// 新建空账本。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 某场景已尝试次数。
    #[must_use]
    pub fn attempts(&self, scenario: FailureScenario) -> u32 {
        self.attempts.get(&scenario).copied().unwrap_or(0)
    }

    /// 某场景最近一次状态；没尝试过返回 [`AttemptState::NotAttempted`]。
    #[must_use]
    pub fn state(&self, scenario: FailureScenario) -> AttemptState {
        self.states.get(&scenario).copied().unwrap_or(AttemptState::NotAttempted)
    }

    /// 全部记录（按发生顺序）。
    #[must_use]
    pub fn records(&self) -> &[RecoveryRecord] {
        &self.records
    }

    /// 生成某场景的紧凑状态投影。
    #[must_use]
    pub fn status(&self, scenario: FailureScenario) -> RecoveryStatus {
        let attempts = self.attempts(scenario);
        let max_attempts = recipe_for(scenario).max_attempts;
        RecoveryStatus {
            scenario,
            attempted: attempts > 0,
            attempts,
            max_attempts,
            attempts_remaining: max_attempts.saturating_sub(attempts),
            state: self.state(scenario),
        }
    }

    /// 追加一条记录并递增 tick。
    fn push_record(&mut self, scenario: FailureScenario, attempt: u32, outcome: RecoveryOutcome) {
        self.tick = self.tick.saturating_add(1);
        self.records.push(RecoveryRecord { tick: self.tick, scenario, attempt, outcome });
    }
}

/// 返回某场景的恢复配方。
///
/// 所有可用场景都有配方；`max_attempts = 0` 表示“不要自动试”，
/// 例如鉴权被拒——重试只会重复拿到 401，还会把账号风控打出来。
#[must_use]
pub fn recipe_for(scenario: FailureScenario) -> RecoveryRecipe {
    match scenario {
        FailureScenario::TeamserverUnreachable => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RetryAfter { delay_ms: TEAMSERVER_RETRY_DELAY_MS }],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
        FailureScenario::AuthenticationRejected => RecoveryRecipe {
            scenario,
            // 不自动重试：token 过期需要人重新签发，重试只会增加失败审计。
            steps: Vec::new(),
            max_attempts: 0,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
        FailureScenario::AgentUnreachable => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RequeryAgent],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
        FailureScenario::ToolTimeout => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RetryAfter { delay_ms: TOOL_TIMEOUT_RETRY_DELAY_MS }],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::LogAndContinue,
        },
        FailureScenario::ApprovalExpired => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RequestFreshApproval],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
        FailureScenario::ContextOverflow => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RecompressContext],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
        FailureScenario::McpHandshakeFailure => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RestartMcpServer],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::Abort,
        },
        FailureScenario::ProviderFailure => RecoveryRecipe {
            scenario,
            steps: vec![RecoveryStep::RetryAfter { delay_ms: TEAMSERVER_RETRY_DELAY_MS }],
            max_attempts: MAX_AUTOMATIC_ATTEMPTS,
            escalation_policy: EscalationPolicy::AlertHuman,
        },
    }
}

/// 尝试一次自动恢复。
///
/// `execute` 由调用方提供：它对每个 [`RecoveryStep`] 执行真实动作并返回结果。
/// 库只负责顺序、次数上限与状态记账，不直接 sleep、不发请求。
///
/// 返回 [`RecoveryOutcome::AlreadyExhausted`] 时**不会调用** `execute`。
pub fn attempt_recovery<F>(
    scenario: FailureScenario,
    ledger: &mut RecoveryLedger,
    mut execute: F,
) -> RecoveryOutcome
where
    F: FnMut(&RecoveryStep) -> StepStatus,
{
    let recipe = recipe_for(scenario);
    let previous = ledger.attempts(scenario);

    if previous >= recipe.max_attempts {
        let reason = if recipe.max_attempts == 0 {
            format!("`{}` 不自动恢复，直接升级人工", scenario.as_str())
        } else {
            format!("`{}` 已用尽 {previous} 次自动恢复尝试，需人工处理", scenario.as_str())
        };
        ledger.states.insert(scenario, AttemptState::Exhausted);
        let outcome = RecoveryOutcome::AlreadyExhausted { reason };
        ledger.push_record(scenario, previous, outcome.clone());
        return outcome;
    }

    let attempt = previous.saturating_add(1);
    ledger.attempts.insert(scenario, attempt);

    let mut completed = 0usize;
    for step in &recipe.steps {
        match execute(step) {
            StepStatus::Succeeded => completed += 1,
            StepStatus::Failed { detail } => {
                // 失败即停：后续步骤多半依赖前一步的结果，硬跑只会放大副作用。
                let outcome = RecoveryOutcome::Escalated {
                    completed,
                    remaining: recipe.steps.len().saturating_sub(completed),
                    policy: recipe.escalation_policy,
                    detail,
                };
                ledger.states.insert(scenario, AttemptState::Escalating);
                ledger.push_record(scenario, attempt, outcome.clone());
                return outcome;
            }
        }
    }

    ledger.states.insert(scenario, AttemptState::Recovered);
    let outcome = RecoveryOutcome::Recovered { steps_taken: completed };
    ledger.push_record(scenario, attempt, outcome.clone());
    outcome
}

/// 把上游的“恢复错误”统一成稳定错误码，便于 CLI 分支。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RecoveryError {
    /// 场景没有配方（保留给未来新增场景时的编译期兜底）。
    #[error("场景 `{scenario}` 没有恢复配方")]
    NoRecipe {
        /// 场景标识。
        scenario: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scenario_has_a_recipe() {
        for scenario in FailureScenario::ALL {
            let recipe = recipe_for(*scenario);
            assert_eq!(recipe.scenario, *scenario);
            if recipe.max_attempts > 0 {
                assert!(!recipe.steps.is_empty(), "{} 允许自动恢复却没有步骤", scenario.as_str());
            }
        }
    }

    #[test]
    fn all_scenarios_have_stable_identifiers() {
        let mut seen = Vec::new();
        for scenario in FailureScenario::ALL {
            let name = scenario.as_str();
            assert!(!seen.contains(&name), "标识重复：{name}");
            assert!(name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_'));
            seen.push(name);
        }
    }

    #[test]
    fn authentication_failure_never_retries_automatically() {
        let recipe = recipe_for(FailureScenario::AuthenticationRejected);
        assert_eq!(recipe.max_attempts, 0);
        assert!(recipe.steps.is_empty());
        assert_eq!(recipe.escalation_policy, EscalationPolicy::AlertHuman);
    }

    #[test]
    fn first_successful_attempt_recovers() {
        let mut ledger = RecoveryLedger::new();
        let outcome = attempt_recovery(FailureScenario::AgentUnreachable, &mut ledger, |_| {
            StepStatus::Succeeded
        });
        assert_eq!(outcome, RecoveryOutcome::Recovered { steps_taken: 1 });
        assert_eq!(ledger.attempts(FailureScenario::AgentUnreachable), 1);
        assert_eq!(ledger.state(FailureScenario::AgentUnreachable), AttemptState::Recovered);
    }

    #[test]
    fn second_attempt_is_refused_without_running_steps() {
        let mut ledger = RecoveryLedger::new();
        let first =
            attempt_recovery(FailureScenario::ToolTimeout, &mut ledger, |_| StepStatus::Succeeded);
        assert!(matches!(first, RecoveryOutcome::Recovered { .. }));

        let mut calls = 0usize;
        let second = attempt_recovery(FailureScenario::ToolTimeout, &mut ledger, |_| {
            calls += 1;
            StepStatus::Succeeded
        });
        assert!(matches!(second, RecoveryOutcome::AlreadyExhausted { .. }));
        assert_eq!(calls, 0, "已用尽时不应再执行任何步骤");
        assert_eq!(ledger.state(FailureScenario::ToolTimeout), AttemptState::Exhausted);
    }

    #[test]
    fn authentication_failure_escalates_without_calling_executor() {
        let mut ledger = RecoveryLedger::new();
        let mut calls = 0usize;
        let outcome =
            attempt_recovery(FailureScenario::AuthenticationRejected, &mut ledger, |_| {
                calls += 1;
                StepStatus::Succeeded
            });
        assert!(matches!(outcome, RecoveryOutcome::AlreadyExhausted { .. }));
        assert_eq!(calls, 0);
        assert_eq!(ledger.attempts(FailureScenario::AuthenticationRejected), 0);
    }

    #[test]
    fn failing_first_step_reports_remaining_steps() {
        let mut ledger = RecoveryLedger::new();
        let outcome = attempt_recovery(FailureScenario::ContextOverflow, &mut ledger, |_| {
            StepStatus::Failed { detail: "压缩后仍超预算".to_string() }
        });
        match outcome {
            RecoveryOutcome::Escalated { completed, remaining, policy, detail } => {
                assert_eq!(completed, 0);
                assert_eq!(remaining, 1);
                assert_eq!(policy, EscalationPolicy::AlertHuman);
                assert_eq!(detail, "压缩后仍超预算");
            }
            other => panic!("期望升级，实际 {other:?}"),
        }
        assert_eq!(ledger.state(FailureScenario::ContextOverflow), AttemptState::Escalating);
    }

    #[test]
    fn failure_stops_after_completed_steps() {
        // 多步场景：MCP 只有一步，这里用自定义配方无法注入，故验证单步计数语义。
        let mut ledger = RecoveryLedger::new();
        let outcome = attempt_recovery(FailureScenario::McpHandshakeFailure, &mut ledger, |_| {
            StepStatus::Failed { detail: "端口被占用".to_string() }
        });
        assert!(matches!(
            outcome,
            RecoveryOutcome::Escalated {
                completed: 0,
                remaining: 1,
                policy: EscalationPolicy::Abort,
                ..
            }
        ));
    }

    #[test]
    fn ledger_records_are_ordered_by_tick() {
        let mut ledger = RecoveryLedger::new();
        let _ = attempt_recovery(FailureScenario::AgentUnreachable, &mut ledger, |_| {
            StepStatus::Succeeded
        });
        let _ = attempt_recovery(FailureScenario::ToolTimeout, &mut ledger, |_| {
            StepStatus::Failed { detail: "超时".to_string() }
        });
        let records = ledger.records();
        assert_eq!(records.len(), 2);
        assert!(records[0].tick < records[1].tick);
        assert_eq!(records[0].scenario, FailureScenario::AgentUnreachable);
        assert_eq!(records[1].scenario, FailureScenario::ToolTimeout);
        assert_eq!(records[1].attempt, 1);
    }

    #[test]
    fn status_before_any_attempt_is_not_attempted() {
        let ledger = RecoveryLedger::new();
        let status = ledger.status(FailureScenario::ProviderFailure);
        assert!(!status.attempted);
        assert_eq!(status.attempts, 0);
        assert_eq!(status.attempts_remaining, MAX_AUTOMATIC_ATTEMPTS);
        assert_eq!(status.state, AttemptState::NotAttempted);
    }

    #[test]
    fn status_after_recovery_reports_zero_remaining() {
        let mut ledger = RecoveryLedger::new();
        let _ = attempt_recovery(FailureScenario::ProviderFailure, &mut ledger, |_| {
            StepStatus::Succeeded
        });
        let status = ledger.status(FailureScenario::ProviderFailure);
        assert!(status.attempted);
        assert_eq!(status.attempts, 1);
        assert_eq!(status.attempts_remaining, 0);
        assert_eq!(status.state, AttemptState::Recovered);
    }

    #[test]
    fn scenarios_are_tracked_independently() {
        let mut ledger = RecoveryLedger::new();
        let _ = attempt_recovery(FailureScenario::ToolTimeout, &mut ledger, |_| {
            StepStatus::Failed { detail: "第一次".to_string() }
        });
        // 另一个场景仍可自动恢复一次。
        let outcome = attempt_recovery(FailureScenario::AgentUnreachable, &mut ledger, |_| {
            StepStatus::Succeeded
        });
        assert!(matches!(outcome, RecoveryOutcome::Recovered { .. }));
        assert_eq!(ledger.attempts(FailureScenario::ToolTimeout), 1);
        assert_eq!(ledger.attempts(FailureScenario::AgentUnreachable), 1);
    }

    #[test]
    fn retry_steps_carry_non_zero_delays() {
        for scenario in [
            FailureScenario::TeamserverUnreachable,
            FailureScenario::ToolTimeout,
            FailureScenario::ProviderFailure,
        ] {
            let recipe = recipe_for(scenario);
            match &recipe.steps[0] {
                RecoveryStep::RetryAfter { delay_ms } => {
                    assert!(*delay_ms > 0, "{} 的重试间隔不能为 0", scenario.as_str());
                }
                other => panic!("{} 第一步应为重试，实际 {other:?}", scenario.as_str()),
            }
        }
    }

    #[test]
    fn step_descriptions_are_human_readable() {
        assert_eq!(RecoveryStep::RetryAfter { delay_ms: 500 }.describe(), "等待 500ms 后重试");
        assert_eq!(RecoveryStep::RequeryAgent.describe(), "重新查询 agent 状态");
        assert_eq!(
            RecoveryStep::EscalateToHuman { reason: "token 过期".to_string() }.describe(),
            "升级人工：token 过期"
        );
    }

    #[test]
    fn step_status_helper_matches_variant() {
        assert!(StepStatus::Succeeded.is_success());
        assert!(!StepStatus::Failed { detail: "x".to_string() }.is_success());
    }

    #[test]
    fn default_ledger_is_empty() {
        let ledger = RecoveryLedger::default();
        assert!(ledger.records().is_empty());
        assert_eq!(ledger.state(FailureScenario::ContextOverflow), AttemptState::NotAttempted);
    }

    #[test]
    fn error_message_names_the_scenario() {
        let error = RecoveryError::NoRecipe { scenario: "unknown".to_string() };
        assert!(error.to_string().contains("unknown"));
    }
}
