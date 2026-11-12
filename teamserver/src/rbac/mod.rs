//! 单机单用户模式下保留的最小权限位与角色映射。
//!
//! 多操作员、RBAC 策略、session token、API key 已整体删除；这里只保留
//! AI 工具调用需要的能力位判定，供 `ai::tools` 在固定单用户身份下复用。

use red_cell_common::config::OperatorRole;

/// 角色授予的能力位。
///
/// 只用于 AI 工具的风险分级，不再参与网络请求鉴权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// 只读访问 teamserver 状态。
    Read,
    /// 向 agent 或 session 下发任务。
    TaskAgents,
    /// 创建、修改、删除 listener。
    ManageListeners,
    /// 其余全部管理操作。
    Admin,
}

impl Permission {
    /// 返回能力的可读名字，用于日志与断言。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::TaskAgents => "task_agents",
            Self::ManageListeners => "manage_listeners",
            Self::Admin => "admin",
        }
    }
}

/// 判断给定角色是否包含某项能力。
///
/// 单机模式下实际身份恒为 [`OperatorRole::Admin`]，此函数保留是为了
/// AI 工具在高风险操作前的显式自检逻辑不被改写。
pub const fn role_grants(role: OperatorRole, permission: Permission) -> bool {
    match role {
        OperatorRole::Admin => true,
        OperatorRole::Operator => matches!(
            permission,
            Permission::Read | Permission::TaskAgents | Permission::ManageListeners
        ),
        OperatorRole::Analyst => matches!(permission, Permission::Read),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Admin 必须拥有全部能力位。
    #[test]
    fn admin_grants_every_permission() {
        for permission in [
            Permission::Read,
            Permission::TaskAgents,
            Permission::ManageListeners,
            Permission::Admin,
        ] {
            assert!(role_grants(OperatorRole::Admin, permission));
        }
    }

    /// 能力位名字用于日志，必须稳定。
    #[test]
    fn permission_labels_are_stable() {
        assert_eq!(Permission::Read.as_str(), "read");
        assert_eq!(Permission::TaskAgents.as_str(), "task_agents");
        assert_eq!(Permission::ManageListeners.as_str(), "manage_listeners");
        assert_eq!(Permission::Admin.as_str(), "admin");
    }
}
