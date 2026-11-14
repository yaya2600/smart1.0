//! 把 profile 里新登记（数据库状态仍为 Created）的 listener 拉起来。
//!
//! 与新进程无关的恢复流程（restore_running）留在 `mod.rs` 编排里；
//! 这里只处理「profile 有、但还没启动」的那一批。

use red_cell_common::config::Profile;
use smartlink_core::database::listeners::ListenerStatus;
use smartlink_edge::listeners::{ListenerManager, ListenerManagerError};

/// 启动 profile 里新登记、但数据库状态仍是 Created 的 listener。
///
/// 已经运行（ListenerAlreadyRunning）视为成功：恢复流程与并发启动都可能撞上它。
pub(super) async fn start_new_profile_listeners(
    listeners: &ListenerManager,
    profile: &Profile,
) -> Result<(), ListenerManagerError> {
    let profile_listener_names = profile_listener_names(profile);
    let summaries = listeners.list().await?;
    let new_profile_listeners: Vec<_> = summaries
        .into_iter()
        .filter(|summary| {
            summary.state.status == ListenerStatus::Created
                && profile_listener_names.iter().any(|name| name == &summary.name)
        })
        .collect();

    for listener in new_profile_listeners {
        match listeners.start(listener.name.as_str()).await {
            Ok(_) | Err(ListenerManagerError::ListenerAlreadyRunning { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    Ok(())
}

/// 收集 profile 里声明的全部 listener 名称（当前只有 HTTP 一类）。
fn profile_listener_names(profile: &Profile) -> Vec<String> {
    profile.listeners.http.iter().map(|listener| listener.name.clone()).collect()
}
