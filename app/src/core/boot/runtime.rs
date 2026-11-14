//! 运行时组件装配：agent 注册表、listener 管理器与 payload 构建服务。
//!
//! 这一层只负责「按 profile 把组件构造出来」，不启动 listener、也不碰数据库连接：
//! 启动顺序与错误分支顺序留在 `mod.rs` 的编排里，保证与原实现完全一致。

use red_cell_common::config::Profile;
use smartlink_core::agents::{AgentRegistry, DEFAULT_MAX_REGISTERED_AGENTS};
use smartlink_core::database::Database;
use smartlink_core::events::EventBus;
use smartlink_core::payload_builder::{PayloadBuildError, PayloadBuilderService};
use smartlink_core::sockets::SocketRelayManager;
use smartlink_edge::listeners::ListenerManager;
use tracing::warn;

use super::BootError;

/// 单次 agent 下载的默认上限（字节）：512 MiB。
const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// 从数据库加载 agent 注册表，并带上 profile 里的注册上限。
///
/// 上限缺省时使用 `DEFAULT_MAX_REGISTERED_AGENTS`，与旧 teamserver 行为一致。
pub(super) async fn load_agents(
    database: &Database,
    profile: &Profile,
) -> Result<AgentRegistry, BootError> {
    AgentRegistry::load_with_max_registered_agents(
        database.clone(),
        profile.teamserver.max_registered_agents.unwrap_or(DEFAULT_MAX_REGISTERED_AGENTS),
    )
    .await
    .map_err(BootError::AgentRegistry)
}

/// 构造 listener 管理器：下载上限、Demon InitSecret 与各可选并发限制。
///
/// 只构造不启动；`sync_profile` / `restore_running` 由 `mod.rs` 按原顺序调用。
pub(super) fn build_listeners(
    profile: &Profile,
    database: &Database,
    agents: &AgentRegistry,
    bus: &EventBus,
    sockets: &SocketRelayManager,
) -> ListenerManager {
    let base_listeners = ListenerManager::with_max_download_bytes(
        database.clone(),
        agents.clone(),
        bus.clone(),
        sockets.clone(),
        profile.teamserver.max_download_bytes.unwrap_or(DEFAULT_MAX_DOWNLOAD_BYTES),
    );

    // InitSecrets（带版本、支持轮换）优先于已废弃的单个 InitSecret；
    // 两者同时设置会被 profile 校验拒绝。
    let mut listeners = if !profile.demon.init_secrets.is_empty() {
        let versioned: Vec<(u8, Vec<u8>)> = profile
            .demon
            .init_secrets
            .iter()
            .map(|entry| (entry.version, entry.secret.as_bytes().to_vec()))
            .collect();
        base_listeners.with_demon_init_secrets(versioned)
    } else {
        base_listeners.with_demon_init_secret(
            profile.demon.init_secret.as_deref().map(|secret| secret.as_bytes().to_vec()),
        )
    }
    .with_demon_allow_legacy_ctr(profile.demon.allow_legacy_ctr);

    if let Some(limit) = profile.teamserver.max_concurrent_downloads_per_agent {
        listeners = listeners.with_max_concurrent_downloads_per_agent(limit);
    }
    if let Some(limit) = profile.teamserver.max_aggregate_download_bytes {
        listeners = listeners.with_max_aggregate_download_bytes(limit);
    }
    if let Some(depth) = profile.teamserver.max_pivot_chain_depth {
        listeners = listeners.with_max_pivot_chain_depth(depth);
    }

    listeners
}

/// 构造 payload 构建服务。
///
/// Demon payload 工具链（MinGW + NASM）是可选依赖：没装工具链的机器
/// 仍可正常跑 listener 和会话，只是 payload 生成返回「工具链不可用」。
/// 除工具链缺失以外的错误（路径非法、模板损坏等）仍按启动失败处理。
pub(super) fn build_payloads(profile: &Profile) -> Result<PayloadBuilderService, BootError> {
    match PayloadBuilderService::from_profile(profile) {
        Ok(builder) => Ok(builder),
        Err(PayloadBuildError::ToolchainUnavailable { message }) => {
            warn!(
                error = %message,
                "Demon payload 构建工具链不可用——payload 生成已禁用；listener 与会话操作不受影响"
            );
            Ok(PayloadBuilderService::unavailable(message))
        }
        Err(error) => Err(BootError::Payload(error)),
    }
}
