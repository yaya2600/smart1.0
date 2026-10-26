//! 工具风险级别与默认拒绝策略。
//!
//! 这里的表是**白名单**：不在表里的工具名一律拒绝，不存在的工具更不能被
//! “猜”出来执行。只读工具可自动执行；写工具必须先创建人工审批，
//! 批准后带一次性 token 才能执行，绝不能只靠改这张表就放行。

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, ToolError};
use crate::tool::{
    TOOL_AGENT_EXEC, TOOL_AGENT_KILL, TOOL_AGENT_LIST, TOOL_AGENT_OUTPUT, TOOL_AGENT_SHOW,
    TOOL_APPROVAL_STATUS, TOOL_AUDIT_LIST, TOOL_FILE_DOWNLOAD, TOOL_FILE_UPLOAD,
    TOOL_LISTENER_CONTROL, TOOL_RESULT_READ, TOOL_SCREENSHOT, TOOL_SMARTLINK_STATUS,
};

/// 工具风险级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// 只读：不改变 teamserver 状态，可自动执行。
    Read,
    /// 需人工确认：写操作，批准后执行一次。
    Confirm,
    /// 高危：写操作且批准时必须精确输入目标标识。
    Danger,
}

impl RiskLevel {
    /// 协议字符串，也是审批库与审计文件里的落盘值。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Confirm => "confirm",
            Self::Danger => "danger",
        }
    }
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

/// 允许自动执行的只读工具。
pub const READ_ONLY_TOOLS: &[ToolPolicy] = &[
    ToolPolicy { name: TOOL_SMARTLINK_STATUS, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_LIST, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_SHOW, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_OUTPUT, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AUDIT_LIST, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_APPROVAL_STATUS, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_RESULT_READ, risk: RiskLevel::Read, read_only: true },
];

/// 全部注册工具。写工具在此表里，但仍必须经过人工审批。
pub const ALL_TOOLS: &[ToolPolicy] = &[
    ToolPolicy { name: TOOL_SMARTLINK_STATUS, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_LIST, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_SHOW, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_OUTPUT, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AUDIT_LIST, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_APPROVAL_STATUS, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_RESULT_READ, risk: RiskLevel::Read, read_only: true },
    ToolPolicy { name: TOOL_AGENT_EXEC, risk: RiskLevel::Confirm, read_only: false },
    ToolPolicy { name: TOOL_FILE_UPLOAD, risk: RiskLevel::Confirm, read_only: false },
    ToolPolicy { name: TOOL_FILE_DOWNLOAD, risk: RiskLevel::Confirm, read_only: false },
    ToolPolicy { name: TOOL_SCREENSHOT, risk: RiskLevel::Confirm, read_only: false },
    ToolPolicy { name: TOOL_AGENT_KILL, risk: RiskLevel::Danger, read_only: false },
    ToolPolicy { name: TOOL_LISTENER_CONTROL, risk: RiskLevel::Confirm, read_only: false },
];

/// 按名字查策略。
#[must_use]
pub fn policy_for(name: &str) -> Option<&'static ToolPolicy> {
    ALL_TOOLS.iter().find(|policy| policy.name == name)
}

/// 放行一个只读工具；写工具与其他情况一律返回错误。
///
/// 错误码刻意区分两种情形：
/// - 表里没有这个名字 → `NOT_FOUND`（调用方写错了工具名）；
/// - 表里有但不是只读 → `POLICY_DENIED`（不能走只读入口）。
pub fn authorize_read_only(name: &str) -> Result<&'static ToolPolicy, ToolError> {
    match policy_for(name) {
        Some(policy) if policy.read_only && policy.risk == RiskLevel::Read => Ok(policy),
        Some(policy) => Err(ToolError::new(
            ErrorCode::PolicyDenied,
            format!("工具 {} 是写工具，必须经过人工审批", policy.name),
        )),
        None => Err(ToolError::new(ErrorCode::NotFound, format!("未知工具 {name}"))),
    }
}

/// 写工具总开关环境变量。
///
/// 缺省开启（与 M1 现状一致）；只有显式写成 `0/false/no/off/disabled` 才关闭。
/// 关闭后 `tools/list` 不再列出写工具，`tools/call` 也直接返回 `POLICY_DENIED`，
/// 而不是只在前端隐藏——开关必须能真正拦住调用。
pub const ENV_WRITE_TOOLS: &str = "RC_AI_WRITE_TOOLS";

/// 解析写工具开关的文本值；纯函数，便于测试。
#[must_use]
pub fn write_tools_enabled_from_value(raw: Option<&str>) -> bool {
    match raw.map(|value| value.trim().to_ascii_lowercase()) {
        Some(value) if matches!(value.as_str(), "0" | "false" | "no" | "off" | "disabled") => false,
        _ => true,
    }
}

/// 读取 `RC_AI_WRITE_TOOLS`；环境变量缺失或为空时按开启处理。
#[must_use]
pub fn write_tools_enabled() -> bool {
    write_tools_enabled_from_value(std::env::var(ENV_WRITE_TOOLS).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool;

    #[test]
    fn every_registered_tool_has_a_policy() {
        // 定义表和策略表必须一一对应，否则 tools/list 会列出无法调用的工具。
        let definitions = tool::definitions();
        assert_eq!(definitions.len(), ALL_TOOLS.len());
        for definition in &definitions {
            let policy = policy_for(definition.name)
                .unwrap_or_else(|| panic!("工具 {} 缺少策略条目", definition.name));
            assert_eq!(policy.read_only, policy.risk == RiskLevel::Read);
        }
    }

    #[test]
    fn authorize_allows_each_read_only_tool() {
        for definition in tool::definitions() {
            if let Some(policy) = policy_for(definition.name) {
                if policy.read_only {
                    let authorized = authorize_read_only(definition.name).unwrap();
                    assert_eq!(authorized.name, definition.name);
                }
            }
        }
    }

    #[test]
    fn write_tool_is_policy_denied_on_read_only_entry() {
        let error = authorize_read_only(TOOL_AGENT_EXEC).unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        assert!(!error.retryable);
    }

    #[test]
    fn unknown_tool_is_not_found() {
        let error = authorize_read_only("no_such_tool").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(!error.retryable);
    }

    #[test]
    fn empty_name_is_rejected() {
        let error = authorize_read_only("").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn approval_decisions_are_not_exposed_as_tools() {
        // 审批动作只能来自本机 CLI / master 人工入口；MCP 工具面只提供
        // 只读的 approval_status 查询，不能创建、批准或拒绝审批。
        for definition in tool::definitions() {
            let name = definition.name;
            assert!(
                !matches!(name, "approve" | "deny" | "decide" | "approval_approve"),
                "发现模型可调用的审批动作工具：{name}"
            );
            if name != TOOL_APPROVAL_STATUS {
                assert!(!name.contains("approv"), "工具 {name} 不应暴露审批动作");
            }
        }

        let status = policy_for(TOOL_APPROVAL_STATUS).expect("approval_status 必须有策略");
        assert_eq!(status.risk, RiskLevel::Read);
        assert!(status.read_only);
    }

    #[test]
    fn write_tools_switch_defaults_on_and_accepts_explicit_off() {
        assert!(write_tools_enabled_from_value(None));
        assert!(write_tools_enabled_from_value(Some("1")));
        assert!(write_tools_enabled_from_value(Some("true")));
        for disabled in ["0", "false", "FALSE", " no ", "off", "disabled"] {
            assert!(!write_tools_enabled_from_value(Some(disabled)), "{disabled}");
        }
    }

    #[test]
    fn risk_level_strings_are_stable() {
        assert_eq!(RiskLevel::Read.as_str(), "read");
        assert_eq!(RiskLevel::Confirm.as_str(), "confirm");
        assert_eq!(RiskLevel::Danger.as_str(), "danger");
        assert_eq!(serde_json::to_string(&RiskLevel::Danger).unwrap(), "\"danger\"");
    }
}
