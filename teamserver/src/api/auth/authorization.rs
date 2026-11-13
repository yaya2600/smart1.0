//! 固定的本地管理员身份提取器。
//!
//! 原 RBAC 守卫（API key + 角色判定）已删除。鉴权边界改为「只监听
//! 127.0.0.1」，因此提取器不再读取请求头，直接返回本地管理员身份。
//! 保留泛型参数与四个别名，让约 40 处 handler 签名零改动。

use std::marker::PhantomData;
use std::ops::Deref;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use crate::app::TeamserverState;

use super::ApiIdentity;

/// 只读能力标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanRead;
/// 下发任务能力标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanTaskAgents;
/// listener 管理能力标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanManageListeners;
/// 管理能力标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanAdminister;

/// 固定身份提取器。
///
/// 不再做权限判定：单用户模式下调用方必然拥有全部能力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiPermissionGuard<P> {
    identity: ApiIdentity,
    _marker: PhantomData<P>,
}

impl<P> Deref for ApiPermissionGuard<P> {
    type Target = ApiIdentity;

    fn deref(&self) -> &Self::Target {
        &self.identity
    }
}

#[cfg(test)]
impl<P> ApiPermissionGuard<P> {
    /// 直接从给定身份构造守卫，绕过提取流程。
    ///
    /// 仅供 handler 单测使用；真实请求走 `FromRequestParts`。
    pub(crate) fn from_identity_for_test(identity: ApiIdentity) -> Self {
        Self { identity, _marker: PhantomData }
    }
}

impl<P> FromRequestParts<TeamserverState> for ApiPermissionGuard<P>
where
    P: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        _parts: &mut Parts,
        _state: &TeamserverState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self { identity: ApiIdentity::local_admin(), _marker: PhantomData })
    }
}

/// 只读访问。
pub type ReadApiAccess = ApiPermissionGuard<CanRead>;
/// listener 管理访问。
pub type ListenerManagementApiAccess = ApiPermissionGuard<CanManageListeners>;
/// 任务下发访问。
pub type TaskAgentApiAccess = ApiPermissionGuard<CanTaskAgents>;
/// 管理访问。
pub type AdminApiAccess = ApiPermissionGuard<CanAdminister>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::auth::AuthMethod;
    use red_cell_common::config::OperatorRole;

    /// 固定身份必须是本地管理员。
    #[test]
    fn local_admin_identity_is_admin_and_local() {
        let identity = ApiIdentity::local_admin();
        assert_eq!(identity.key_id, "local");
        assert_eq!(identity.role, OperatorRole::Admin);
        assert_eq!(identity.auth_method, AuthMethod::Local);
    }

    /// 测试构造器必须保留给定身份。
    #[test]
    fn from_identity_for_test_preserves_identity() {
        let guard =
            ApiPermissionGuard::<CanRead>::from_identity_for_test(ApiIdentity::local_admin());
        assert_eq!(guard.key_id, "local");
    }
}
