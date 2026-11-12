//! REST API 运行时状态。
//!
//! 单机单用户模式下不再有 API key、会话令牌、限流与失败计数；
//! `/api/v1` 只监听 127.0.0.1，身份固定为本地管理员。
//! 本模块只保留两件事：固定身份类型与内置 AI 运行时。

mod authorization;

use std::sync::Arc;

use red_cell_common::config::{OperatorRole, Profile};
use serde::Serialize;
use utoipa::ToSchema;

use crate::ai::run::AiRuntime;

pub use authorization::{
    AdminApiAccess, ApiPermissionGuard, ListenerManagementApiAccess, ReadApiAccess,
    TaskAgentApiAccess,
};

/// 调用方身份来源。
///
/// 单机部署只剩本地一种，保留枚举是为了 JSON 结构与前端类型兼容。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// 本机进程直连，无需凭据。
    Local,
}

/// 已解析的 REST 身份。
///
/// 固定为本地管理员；保留 `key_id` 字段让响应里的审计字段有值可填。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiIdentity {
    /// 调用方标识，单机模式恒为 `local`。
    pub key_id: String,
    /// 能力角色，单机模式恒为管理员。
    pub role: OperatorRole,
    /// 身份来源，单机模式恒为本地。
    pub auth_method: AuthMethod,
}

impl ApiIdentity {
    /// 构造本地管理员身份。
    #[must_use]
    pub fn local_admin() -> Self {
        Self {
            key_id: "local".to_owned(),
            role: OperatorRole::Admin,
            auth_method: AuthMethod::Local,
        }
    }
}

/// `/api/v1` 共享运行时状态。
#[derive(Debug, Clone)]
pub struct ApiRuntime {
    /// teamserver 内置 AI 运行时。
    ///
    /// 从 profile 构造一次，之后由 `/api/v1/ai/*` 复用；未配置 AI 块时是禁用态。
    ai: Arc<AiRuntime>,
}

impl ApiRuntime {
    /// 从已校验的 profile 构造 REST 运行时。
    ///
    /// # Errors
    ///
    /// profile 中 AI 配置非法时返回错误。
    pub fn from_profile(profile: &Profile) -> Result<Self, crate::TeamserverError> {
        Self::from_profile_with_database(profile, None)
    }

    /// 与 [`Self::from_profile`] 相同，但可绑定 teamserver 数据库。
    ///
    /// 绑定后内置 AI 会把对话历史按 `session_id` 写入 SQLite，重启后仍能恢复上下文。
    pub fn from_profile_with_database(
        profile: &Profile,
        database: Option<&crate::database::Database>,
    ) -> Result<Self, crate::TeamserverError> {
        Ok(Self {
            ai: Arc::new(match database {
                Some(database) => AiRuntime::from_profile(profile)?.with_database(database),
                None => AiRuntime::from_profile(profile)?,
            }),
        })
    }

    /// 返回内置 AI 运行时。
    #[must_use]
    pub fn ai_runtime(&self) -> &Arc<AiRuntime> {
        &self.ai
    }
}
