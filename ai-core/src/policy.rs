//! 工具风险级别与默认拒绝策略。
//!
//! 这里的表是**白名单**：不在表里的工具名一律拒绝，不存在的工具更不能被
//! “猜”出来执行。M0 只有只读工具，写工具在 M1 落地时再往表里加，并且必须
//! 走审批流程，不能只靠改这张表就放行。

use crate::error::{ErrorCode, ToolError};
use crate::tool::{
    TOOL_AGENT_LIST, TOOL_AGENT_OUTPUT, TOOL_AGENT_SHOW, TOOL_AUDIT_LIST, TOOL_SMARTLINK_STATUS,
};

/// 工具风险级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    /// 只读：不改变 teamserver 状态，可自动执行。
    Read,
    /// 需人工确认：写操作，M0 不提供。
    Confirm,
    /// 高危：写操作且需要操作员二次输入目标标识，M0 不提供。
    Danger,
}

/// 单个工具的策略条目。
#[derive(Debug, Clone, Copy)]
pub struct ToolPolicy {
    /// 工具名，与 `tool::definitions()` 里的 `name` 必须一致。
    pub name: &'static str,
    /// 风险级别。
    pub risk: RiskLevel,
    /// 是否只读。与 `risk == Read` 同时成立才允许自动执行。
    pub read_only: bool,
}

/// M0 允许自动执行的全部工具。
pub const READ_ONLY_TOOLS: &[ToolPolicy] = &[
    ToolPolicy { name: TOOL_SMARTLINK_STATUS, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_LIST, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_SHOW, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_OUTPUT, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AUDIT_LIST, risk: RiskLevel::Read, read_only: true },
];

/// 按名字查策略。
#[must_use]
pub fn policy_for(name: &str) -> Option<&'static ToolPolicy> {
    READ_ONLY_TOOLS.iter().find(|policy| policy.name == name)
}

/// 放行一个只读工具；其他情况一律返回错误。
///
/// 错误码刻意区分两种情形：
/// - 表里没有这个名字 → `NOT_FOUND`（调用方写错了工具名）；
/// - 表里有但不是只读 → `POLICY_DENIED`（策略不允许，重试无用）。
pub fn authorize_read_only(name: &str) -> Result<&'static ToolPolicy, ToolError> {
    match policy_for(name) {
        Some(policy) if policy.read_only && policy.risk == RiskLevel::Read => Ok(policy),
        Some(policy) => Err(ToolError::new(
            ErrorCode::PolicyDenied,
            format!("工具 {} 不是只读工具，M0 只放行只读能力", policy.name),
        )),
        None => Err(ToolError::new(ErrorCode::NotFound, format!("未知工具 {name}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool;

    #[test]
    fn every_registered_tool_has_a_read_only_policy() {
        // 定义表和策略表必须一一对应，否则 tools/list 会列出无法调用的工具。
        let definitions = tool::definitions();
        assert_eq!(definitions.len(), READ_ONLY_TOOLS.len());
        for definition in &definitions {
            let policy = policy_for(definition.name)
                .unwrap_or_else(|| panic!("工具 {} 缺少策略条目", definition.name));
            assert!(policy.read_only, "工具 {} 必须只读", definition.name);
            assert_eq!(policy.risk, RiskLevel::Read);
        }
    }

    #[test]
    fn authorize_allows_each_registered_tool() {
        for definition in tool::definitions() {
            let policy = authorize_read_only(definition.name).unwrap();
            assert_eq!(policy.name, definition.name);
        }
    }

    #[test]
    fn unknown_tool_is_not_found() {
        let error = authorize_read_only("agent_exec").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(!error.retryable);
    }

    #[test]
    fn empty_name_is_rejected() {
        let error = authorize_read_only("").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }
}
