//! 把数据库里登记过、但状态仍是 Created 的 listener 拉起来。
//!
//! 进程重启后 `restore_running()` 负责恢复上次处于 Running 的条目；这里只处理
//! 「入过库但从未启动成功」的那一批，避免用户建了 listener 却因为进程退出而
//! 永远停在 Created。

use smartlink_core::database::listeners::ListenerStatus;
use smartlink_edge::listeners::{ListenerManager, ListenerManagerError};

/// 启动数据库里登记过、但状态仍是 Created 的 listener。
///
/// 已经运行（ListenerAlreadyRunning）视为成功：恢复流程与并发启动都可能撞上它。
pub(super) async fn start_created_listeners(
    listeners: &ListenerManager,
) -> Result<(), ListenerManagerError> {
    let summaries = listeners.list();
    let summaries = summaries.await?;
    let created: Vec<_> = summaries
        .into_iter()
        .filter(|summary| summary.state.status == ListenerStatus::Created)
        .collect();

    for listener in created {
        match listeners.start(listener.name.as_str()).await {
            Ok(_) | Err(ListenerManagerError::ListenerAlreadyRunning { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    Ok(())
}
