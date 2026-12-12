//! 把数据库里登记过、但状态仍是 Created 的 listener 拉起来。
//!
//! 进程重启后 `restore_running()` 负责恢复上次处于 Running 的条目；这里只处理
//! 「入过库但从未启动成功」的那一批，避免用户建了 listener 却因为进程退出而
//! 永远停在 Created。单个失败只告警，不阻断启动：状态已落库为 Error，界面就是
//! 修正配置的地方。

use std::path::Path;

use red_cell_common::ListenerConfig;
use smartlink_core::database::listeners::ListenerStatus;
use smartlink_edge::listeners::{ListenerManager, ListenerManagerError};
use tracing::{info, warn};

use super::super::listener_tls::ensure_https_listener_cert;

/// 启动前为历史未配置证书的 HTTPS 监听器自动补签并持久化自签证书。
///
/// 必须在 `restore_running()` 与 `start_created_listeners()` 之前执行：
/// 历史版本留空证书时只在内存里生成一次性证书，Specter / Phantom 构建时拿不到
/// `PINNED_CERT_PEM` 导致无法握手；这里统一落盘并写回数据库后再启动监听。
pub(super) async fn backfill_missing_https_certs(listeners: &ListenerManager, data_dir: &Path) {
    let summaries = match listeners.list().await {
        Ok(list) => list,
        Err(error) => {
            warn!(error = %error, "启动补签 HTTPS 证书时读取 listener 列表失败，跳过本次补签");
            return;
        }
    };

    for summary in summaries {
        let ListenerConfig::Http(http) = &summary.config;
        if !http.secure || http.cert.is_some() {
            continue;
        }
        let mut updated = summary.config.clone();
        match ensure_https_listener_cert(data_dir, &mut updated, false) {
            Ok(true) => match listeners.update(updated).await {
                Ok(_) => info!(
                    listener = %summary.name,
                    "已为历史 HTTPS 监听器补签并持久化自签证书"
                ),
                Err(error) => warn!(
                    listener = %summary.name,
                    error = %error,
                    "回写历史 HTTPS 监听器持久化证书失败"
                ),
            },
            Ok(false) => {}
            Err(error) => warn!(
                listener = %summary.name,
                error = %error,
                "为历史 HTTPS 监听器自动签发自签证书失败"
            ),
        }
    }
}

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
