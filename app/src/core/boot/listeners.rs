//! 把数据库里登记过、但状态仍是 Created 的 listener 拉起来。
//!
//! 进程重启后 `restore_running()` 负责恢复上次处于 Running 的条目；这里只处理
//! 「入过库但从未启动成功」的那一批，避免用户建了 listener 却因为进程退出而
//! 永远停在 Created。单个失败只告警，不阻断启动：状态已落库为 Error，界面就是
//! 修正配置的地方。

use smartlink_core::database::listeners::ListenerStatus;
use smartlink_edge::listeners::{ListenerManager, ListenerManagerError};
use tracing::warn;

/// 启动数据库里登记过、但状态仍是 Created 的 listener。
///
/// 已经运行（ListenerAlreadyRunning）视为成功：恢复流程与并发启动都可能撞上它。
/// 其它错误只告警并继续处理后续条目，避免一个坏配置拖死整批 listener。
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
            Err(error) => {
                warn!(
                    listener = listener.name.as_str(),
                    error = %error,
                    "Created listener 启动失败，状态已落库为 Error；请在界面修正"
                );
            }
        }
    }

    Ok(())
}
