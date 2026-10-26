//! 审批凭证的作用域与使用次数校验。
//!
//! 借鉴 claw-code 的 `runtime/src/approval_tokens.rs`：
//! <https://github.com/ultraworkers/claw-code>，MIT 许可，参考提交 `8aab1d4`。
//!
//! 与 [`crate::approval`] 的分工：
//! - `approval` 负责“生成 / 决定 / 落盘 / 一次性 token”，是业务存储；
//! - 本模块只回答一个纯函数问题：**这张已批准的凭证，能不能用来执行这次请求？**
//!   它不读写磁盘，便于在执行前、执行中、重放检测时复用同一套判定。
//!
//! 判定顺序（不可调换，任何一步失败都必须立刻拒绝）：
//! 1. 凭证状态是否仍可用；
//! 2. 是否已过期；
//! 3. 使用次数是否耗尽；
//! 4. 请求是否落在凭证的作用域内；
//! 5. 执行者是否就是被批准的那个执行者。
//!
//! 第 5 步是 claw-code 里最容易被忽略、也最值钱的一条：审批给的是“谁”执行，
//! 不是“任何拿到 token 的人都能执行”。跨进程重放、把 token 转给别人，
//! 都会在这里被拦下。

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::ErrorCode;

/// 默认只允许使用一次：审批是“这一次”，不是“这一类”。
pub const DEFAULT_MAX_USES: u32 = 1;

/// 凭证状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantStatus {
    /// 已批准、尚未使用完。
    Active,
    /// 已用完（`uses >= max_uses`）。
    Used,
    /// 被追加撤销。
    Revoked,
    /// 已过期（由时间推导，不单独存储）。
    Expired,
    /// 曾被拒绝。
    Denied,
}

impl GrantStatus {
    /// 稳定字符串，写日志与协议字段。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Used => "used",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
            Self::Denied => "denied",
        }
    }

    /// 是否还能用于执行。
    #[must_use]
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// 一张审批凭证覆盖的作用范围。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalScope {
    /// 策略名（例如 `read-only` / `write-tools`）。
    pub policy: String,
    /// 具体动作（工具名 + 动词，例如 `agent.exec`）。
    pub action: String,
    /// 目标对象（agent id / 主机名 / 目标标识）。
    pub target: String,
    /// 操作者身份。
    pub operator: String,
    /// 会话 id：同一个人不同会话的审批不互通。
    pub session_id: String,
    /// 仓库限定；`None` 表示不限定（仅对可选的仓库维度生效）。
    pub repository: Option<String>,
    /// 分支限定；`None` 表示不限定。
    pub branch: Option<String>,
}

impl ApprovalScope {
    /// 只填必填维度的便捷构造。
    #[must_use]
    pub fn new(
        policy: impl Into<String>,
        action: impl Into<String>,
        target: impl Into<String>,
        operator: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        Self {
            policy: policy.into(),
            action: action.into(),
            target: target.into(),
            operator: operator.into(),
            session_id: session_id.into(),
            repository: None,
            branch: None,
        }
    }

    /// 检查本次请求是否被本作用域覆盖。
    ///
    /// 仓库/分支是“可选维度”：凭证为 `None` 表示不限定，
    /// 请求里有值也不算越界；凭证有值时则必须完全一致。
    pub fn covers(&self, request: &ApprovalScope) -> Result<(), ScopeViolation> {
        check_field(field::POLICY, &self.policy, &request.policy)?;
        check_field(field::ACTION, &self.action, &request.action)?;
        check_field(field::TARGET, &self.target, &request.target)?;
        check_field(field::OPERATOR, &self.operator, &request.operator)?;
        check_field(field::SESSION, &self.session_id, &request.session_id)?;
        check_optional_field(field::REPOSITORY, &self.repository, &request.repository)?;
        check_optional_field(field::BRANCH, &self.branch, &request.branch)?;
        Ok(())
    }
}

/// 作用域维度名，用于错误信息与审计。
pub mod field {
    /// 策略维度。
    pub const POLICY: &str = "policy";
    /// 动作维度。
    pub const ACTION: &str = "action";
    /// 目标维度。
    pub const TARGET: &str = "target";
    /// 操作者维度。
    pub const OPERATOR: &str = "operator";
    /// 会话维度。
    pub const SESSION: &str = "session_id";
    /// 仓库维度。
    pub const REPOSITORY: &str = "repository";
    /// 分支维度。
    pub const BRANCH: &str = "branch";
}

/// 上下文列表（append-only）里的一条授权记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalGrant {
    /// 凭证覆盖的作用域。
    pub scope: ApprovalScope,
    /// 当前状态。
    pub status: GrantStatus,
    /// 过期时间（Unix 秒）；`None` 表示不过期，仅用于测试或本地开发。
    pub expires_unix: Option<i64>,
    /// 允许使用的次数。
    pub max_uses: u32,
    /// 已使用次数。
    pub uses: u32,
    /// 被批准的执行者；`None` 表示不绑定（不推荐，默认构造会绑定）。
    pub approved_executor: Option<String>,
    /// 由哪张凭证委托而来，用于委托链审计。
    pub delegated_from: Option<String>,
}

impl ApprovalGrant {
    /// 构造一张一次性凭证。
    #[must_use]
    pub fn new(
        scope: ApprovalScope,
        approved_executor: impl Into<String>,
        expires_unix: Option<i64>,
    ) -> Self {
        Self {
            scope,
            status: GrantStatus::Active,
            expires_unix,
            max_uses: DEFAULT_MAX_USES,
            uses: 0,
            approved_executor: Some(approved_executor.into()),
            delegated_from: None,
        }
    }

    /// 剩余的可用次数。
    #[must_use]
    pub const fn remaining_uses(&self) -> u32 {
        self.max_uses.saturating_sub(self.uses)
    }

    /// 撤销这张凭证。
    ///
    /// 这里只改内存状态；审计落盘由调用方负责，
    /// 因为“撤销”必须和“拒绝执行”在同一个事务里记录，否则日志会出现断点。
    pub fn revoke(&mut self) {
        self.status = GrantStatus::Revoked;
    }
}

/// 校验失败原因。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScopeViolation {
    /// 状态不可用。
    #[error("凭证状态为 {status}，不能用于执行")]
    Status {
        /// 当前状态字符串。
        status: &'static str,
    },
    /// 已过期。
    #[error("凭证已于 {expires_unix} 过期（当前 {now_unix}）")]
    Expired {
        /// 过期时间。
        expires_unix: i64,
        /// 判定时刻。
        now_unix: i64,
    },
    /// 次数耗尽。
    #[error("凭证已用 {uses}/{max_uses} 次")]
    UsesExhausted {
        /// 已用次数。
        uses: u32,
        /// 上限。
        max_uses: u32,
    },
    /// 作用域不匹配。
    #[error("凭证作用域 {field} 不匹配：凭证={expected:?} 请求={actual:?}")]
    ScopeMismatch {
        /// 维度名。
        field: &'static str,
        /// 凭证里的值。
        expected: String,
        /// 请求里的值。
        actual: String,
    },
    /// 执行者不匹配。
    #[error("凭证绑定执行者 {expected:?}，当前执行者 {actual:?}")]
    ExecutorMismatch {
        /// 被批准的执行者。
        expected: String,
        /// 当前执行者。
        actual: String,
    },
}

impl ScopeViolation {
    /// 映射到既有稳定错误码，调用方不需要新增分支。
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Expired { .. } => ErrorCode::ApprovalExpired,
            Self::Status { .. } | Self::UsesExhausted { .. } => ErrorCode::ApprovalDenied,
            Self::ScopeMismatch { .. } | Self::ExecutorMismatch { .. } => ErrorCode::ApprovalDenied,
        }
    }
}

/// 纯校验：不修改凭证。
///
/// 顺序固定，任何一步失败立即返回；调用方不要自己重排。
pub fn validate_grant(
    grant: &ApprovalGrant,
    request: &ApprovalScope,
    executor: &str,
    now_unix: i64,
) -> Result<(), ScopeViolation> {
    // 1. 状态
    if !grant.status.is_usable() {
        return Err(ScopeViolation::Status { status: grant.status.as_str() });
    }

    // 2. 过期
    if let Some(expires_unix) = grant.expires_unix
        && now_unix >= expires_unix
    {
        return Err(ScopeViolation::Expired { expires_unix, now_unix });
    }

    // 3. 次数
    if grant.uses >= grant.max_uses {
        return Err(ScopeViolation::UsesExhausted { uses: grant.uses, max_uses: grant.max_uses });
    }

    // 4. 作用域
    grant.scope.covers(request)?;

    // 5. 执行者
    if let Some(expected) = &grant.approved_executor
        && expected != executor
    {
        return Err(ScopeViolation::ExecutorMismatch {
            expected: expected.clone(),
            actual: executor.to_string(),
        });
    }

    Ok(())
}

/// 校验并消费一次：成功时 `uses += 1`，用满自动置为 `Used`。
///
/// 注意：这里只改内存里的凭证对象。真正落盘由调用方在事务里完成，
/// 避免“先扣次数后执行失败”导致凭证白白作废。
pub fn consume_grant(
    grant: &mut ApprovalGrant,
    request: &ApprovalScope,
    executor: &str,
    now_unix: i64,
) -> Result<u32, ScopeViolation> {
    validate_grant(grant, request, executor, now_unix)?;
    grant.uses = grant.uses.saturating_add(1);
    if grant.uses >= grant.max_uses {
        grant.status = GrantStatus::Used;
    }
    Ok(grant.remaining_uses())
}

/// 委托是否合法：子凭证的作用域必须是父凭证作用域的子集。
///
/// 只允许“收窄”，不允许“扩大”——否则一次审批可以被委托成任意范围。
pub fn validate_delegation(
    parent: &ApprovalScope,
    child: &ApprovalScope,
) -> Result<(), ScopeViolation> {
    parent.covers(child)
}

fn check_field(field: &'static str, expected: &str, actual: &str) -> Result<(), ScopeViolation> {
    if expected == actual {
        return Ok(());
    }
    Err(ScopeViolation::ScopeMismatch {
        field,
        expected: expected.to_string(),
        actual: actual.to_string(),
    })
}

fn check_optional_field(
    field: &'static str,
    expected: &Option<String>,
    actual: &Option<String>,
) -> Result<(), ScopeViolation> {
    match expected {
        // 凭证不限定该维度，任何请求值都放行。
        None => Ok(()),
        Some(expected) => {
            let actual_value = actual.as_deref().unwrap_or_default();
            check_field(field, expected, actual_value)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> ApprovalScope {
        ApprovalScope::new("write-tools", "agent.exec", "agent-01", "op-1", "sess-1")
    }

    #[test]
    fn matching_request_is_accepted() {
        let grant = ApprovalGrant::new(scope(), "executor-a", Some(2_000));
        assert_eq!(validate_grant(&grant, &scope(), "executor-a", 1_000), Ok(()));
    }

    #[test]
    fn revoked_grant_is_rejected_before_expiry_checks() {
        let mut grant = ApprovalGrant::new(scope(), "executor-a", Some(2_000));
        grant.status = GrantStatus::Revoked;
        assert_eq!(
            validate_grant(&grant, &scope(), "executor-a", 1_000),
            Err(ScopeViolation::Status { status: "revoked" })
        );
    }

    #[test]
    fn expired_grant_is_rejected_at_the_boundary() {
        let grant = ApprovalGrant::new(scope(), "executor-a", Some(1_000));
        // now == expires 视为过期（fail-closed），不赌“还差一秒”。
        assert!(matches!(
            validate_grant(&grant, &scope(), "executor-a", 1_000),
            Err(ScopeViolation::Expired { .. })
        ));
    }

    #[test]
    fn grant_without_expiry_never_expires() {
        let grant = ApprovalGrant::new(scope(), "executor-a", None);
        assert_eq!(validate_grant(&grant, &scope(), "executor-a", i64::MAX), Ok(()));
    }

    #[test]
    fn exhausted_grant_is_rejected() {
        let mut grant = ApprovalGrant::new(scope(), "executor-a", None);
        grant.uses = 1;
        assert_eq!(
            validate_grant(&grant, &scope(), "executor-a", 0),
            Err(ScopeViolation::UsesExhausted { uses: 1, max_uses: 1 })
        );
    }

    #[test]
    fn different_target_is_rejected() {
        let grant = ApprovalGrant::new(scope(), "executor-a", None);
        let mut request = scope();
        request.target = "agent-02".to_string();
        assert_eq!(
            validate_grant(&grant, &request, "executor-a", 0),
            Err(ScopeViolation::ScopeMismatch {
                field: field::TARGET,
                expected: "agent-01".to_string(),
                actual: "agent-02".to_string(),
            })
        );
    }

    #[test]
    fn different_session_is_rejected() {
        let grant = ApprovalGrant::new(scope(), "executor-a", None);
        let mut request = scope();
        request.session_id = "sess-2".to_string();
        assert!(matches!(
            validate_grant(&grant, &request, "executor-a", 0),
            Err(ScopeViolation::ScopeMismatch { field: field::SESSION, .. })
        ));
    }

    #[test]
    fn other_executor_cannot_reuse_the_token() {
        let grant = ApprovalGrant::new(scope(), "executor-a", None);
        assert_eq!(
            validate_grant(&grant, &scope(), "executor-b", 0),
            Err(ScopeViolation::ExecutorMismatch {
                expected: "executor-a".to_string(),
                actual: "executor-b".to_string(),
            })
        );
    }

    #[test]
    fn optional_repository_dimension_acts_as_wildcard_when_absent() {
        let grant = ApprovalGrant::new(scope(), "executor-a", None);
        let mut request = scope();
        request.repository = Some("smart1.0".to_string());
        request.branch = Some("main".to_string());
        assert_eq!(validate_grant(&grant, &request, "executor-a", 0), Ok(()));
    }

    #[test]
    fn constrained_repository_must_match_exactly() {
        let mut grant_scope = scope();
        grant_scope.repository = Some("smart1.0".to_string());
        let grant = ApprovalGrant::new(grant_scope, "executor-a", None);
        let mut request = scope();
        request.repository = Some("other-repo".to_string());
        assert!(matches!(
            validate_grant(&grant, &request, "executor-a", 0),
            Err(ScopeViolation::ScopeMismatch { field: field::REPOSITORY, .. })
        ));
    }

    #[test]
    fn consuming_marks_the_grant_used_after_the_last_use() {
        let mut grant = ApprovalGrant::new(scope(), "executor-a", None);
        assert_eq!(grant.remaining_uses(), 1);
        assert_eq!(consume_grant(&mut grant, &scope(), "executor-a", 0), Ok(0));
        assert_eq!(grant.status, GrantStatus::Used);
        assert!(matches!(
            consume_grant(&mut grant, &scope(), "executor-a", 0),
            Err(ScopeViolation::Status { .. })
        ));
    }

    #[test]
    fn failed_validation_does_not_consume_a_use() {
        let mut grant = ApprovalGrant::new(scope(), "executor-a", None);
        let _ = consume_grant(&mut grant, &scope(), "executor-b", 0);
        assert_eq!(grant.uses, 0);
        assert_eq!(grant.remaining_uses(), 1);
    }

    #[test]
    fn delegation_cannot_widen_the_scope() {
        let parent = scope();
        let mut child = scope();
        child.target = "agent-02".to_string();
        assert!(matches!(
            validate_delegation(&parent, &child),
            Err(ScopeViolation::ScopeMismatch { field: field::TARGET, .. })
        ));
        assert_eq!(validate_delegation(&parent, &scope()), Ok(()));
    }

    #[test]
    fn violation_codes_reuse_existing_stable_codes() {
        assert_eq!(
            ScopeViolation::Expired { expires_unix: 1, now_unix: 2 }.code(),
            ErrorCode::ApprovalExpired
        );
        assert_eq!(
            ScopeViolation::ExecutorMismatch { expected: "a".to_string(), actual: "b".to_string() }
                .code(),
            ErrorCode::ApprovalDenied
        );
    }
}
