//! Role-based access control for REST and operator WebSocket actions.

mod permissions;
mod policy;
mod roles;

#[cfg(test)]
mod tests;

pub use permissions::{
    AdminAccess, CanAdminister, CanManageListeners, CanRead, CanTaskAgents,
    ListenerManagementAccess, Permission, PermissionMarker, ReadAccess, RequirePermission,
    TaskAgentAccess,
};
pub use policy::{
    AuthenticatedOperator, AuthorizationError, authorize_agent_group_access,
    authorize_listener_access, authorize_websocket_command,
};
// 仅内部使用：从请求头提取 session token，不对外暴露为公共 API。
pub(crate) use policy::{SESSION_TOKEN_HEADER, session_token};
pub use roles::{authorize_permission, role_grants};
