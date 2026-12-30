//! 远程目标与凭据命令（M1）：目标簿 CRUD + 保险箱写入 / 存在性查询。
//!
//! 契约见 `master/src/lib/remoteApi.ts`。本层只做三件事：
//! 1. 把前端的 camelCase 输入校验成 `RemoteTargetDraft`（协议只认 ssh / rdp）；
//! 2. 按“先落凭据、再落指针”的顺序协调目标簿与保险箱两张表；
//! 3. 把领域快照拍平成前端契约里的 `TargetView`。
//!
//! 明文密码只在本文件内以 `&str` 过一遍 `RemoteVault::put`，不进日志、
//! 不进返回体；`TargetView.credentialRef` 只是不透明引用，前端拿不到密码。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use smartlink_app::Core;
use smartlink_app::core::remote_targets::RemoteTargetError;
use smartlink_core::database::TeamserverError;
use smartlink_core::remote::targets::{parse_protocol, protocol_as_str};
use smartlink_core::remote::{RemoteTarget, RemoteTargetDraft};
use tauri::State;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// 数据库错误统一前缀：前端按首个冒号前的内容分支。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写远程配置失败：{error}")
}

/// 目标编排错误映射到前端契约前缀。
fn target_error(error: RemoteTargetError) -> String {
    match error {
        RemoteTargetError::NotFound(id) => format!("NOT_FOUND: 远程目标 {id} 不存在"),
        RemoteTargetError::Database(err) => db_error(err),
    }
}

/// 参数校验失败统一前缀。
fn invalid_args(reason: &str) -> String {
    format!("INVALID_ARGS: {reason}")
}

/// 前端契约的协议文案。
const PROTOCOL_SSH: &str = "ssh";
/// 前端契约的协议文案。
const PROTOCOL_RDP: &str = "rdp";

/// 列表 / 回显用的目标快照。
///
/// 字段名按前端契约的 camelCase 逐字输出；`protocol` 是字符串而不是枚举，
/// 因为 `RemoteProtocol` 不是 serde 类型（见 `core/src/remote/session.rs`）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetView {
    /// 自增主键。
    pub id: i64,
    /// `"ssh"` 或 `"rdp"`。
    pub protocol: String,
    /// 目标主机。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 展示标题。
    pub title: String,
    /// 保险箱引用；`null` 表示尚未保存密码。
    pub credential_ref: Option<String>,
    /// 创建时刻（Unix 毫秒）。
    pub created_at_ms: i64,
    /// 最近修改时刻（Unix 毫秒）。
    pub updated_at_ms: i64,
    /// 最近使用时刻（Unix 毫秒）；`null` 表示从未用过。
    pub last_used_at_ms: Option<i64>,
}

impl From<RemoteTarget> for TargetView {
    fn from(target: RemoteTarget) -> Self {
        Self {
            id: target.id,
            protocol: protocol_as_str(target.protocol).to_owned(),
            host: target.host,
            port: target.port,
            username: target.username,
            title: target.title,
            credential_ref: target.credential_ref,
            created_at_ms: target.created_at_ms,
            updated_at_ms: target.updated_at_ms,
            last_used_at_ms: target.last_used_at_ms,
        }
    }
}

/// 新建 / 更新目标的输入。
///
/// 用字符串接协议而不是直接接枚举：Tauri 的 JSON 反序列化对未知枚举值会抛出
/// 难懂的 serde 错误，这里自己映射成一句中文。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftInput {
    /// `"ssh"` 或 `"rdp"`。
    pub protocol: String,
    /// 目标主机。
    pub host: String,
    /// 目标端口（已由 u16 约束在 0..=65535，命令层再拒绝 0）。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 展示标题。
    pub title: String,
}

/// 端口下限：0 不是合法 TCP 端口。
const MIN_PORT: u16 = 1;

impl DraftInput {
    /// 校验并折叠成仓储输入。
    fn into_draft(self) -> Result<RemoteTargetDraft, String> {
        let protocol = match self.protocol.as_str() {
            PROTOCOL_SSH => parse_protocol(PROTOCOL_SSH),
            PROTOCOL_RDP => parse_protocol(PROTOCOL_RDP),
            _ => return Err(invalid_args("协议必须是 ssh 或 rdp")),
        }
        .map_err(|_| invalid_args("协议必须是 ssh 或 rdp"))?;
        let host = self.host.trim();
        if host.is_empty() {
            return Err(invalid_args("主机不能为空"));
        }
        if self.port < MIN_PORT {
            return Err(invalid_args("端口必须在 1..=65535 之间"));
        }
        Ok(RemoteTargetDraft {
            protocol,
            host: host.to_owned(),
            port: self.port,
            username: self.username,
            title: self.title,
        })
    }
}

/// 列出全部远程目标；已用过的排在前面，从未用过的沉底。
#[tauri::command]
pub async fn remote_list_targets(state: State<'_, Arc<Core>>) -> Result<Vec<TargetView>, String> {
    let targets = state.list_remote_targets().await.map_err(db_error)?;
    Ok(targets.into_iter().map(TargetView::from).collect())
}

/// 新建目标；`secret` 非空时先写保险箱再把引用落到目标上。
#[tauri::command]
pub async fn remote_create_target(
    state: State<'_, Arc<Core>>,
    draft: DraftInput,
    secret: Option<String>,
) -> Result<i64, String> {
    let draft = draft.into_draft()?;
    state.create_remote_target(&draft, secret.as_deref()).await.map_err(db_error)
}

/// 覆盖目标的可编辑字段；不动凭据与“最近使用”时间。
#[tauri::command]
pub async fn remote_update_target(
    state: State<'_, Arc<Core>>,
    id: i64,
    draft: DraftInput,
) -> Result<(), String> {
    let draft = draft.into_draft()?;
    state.update_remote_target(id, &draft).await.map_err(target_error)
}

/// 删除目标并连带删除它的凭据与残留缩略图。
#[tauri::command]
pub async fn remote_delete_target(state: State<'_, Arc<Core>>, id: i64) -> Result<(), String> {
    let existing = state.get_remote_target(id).await.map_err(db_error)?;
    state.delete_remote_target(id).await.map_err(db_error)?;
    if let Some(target) = existing {
        let thumb_key = format!(
            "{REMOTE_THUMB_KEY_PREFIX}{}://{}:{}",
            protocol_as_str(target.protocol),
            target.host,
            target.port
        );
        let _ = state.db.settings().delete(&thumb_key).await;
    }
    Ok(())
}

/// 保存 / 替换一个目标的口令。
#[tauri::command]
pub async fn remote_save_credential(
    state: State<'_, Arc<Core>>,
    id: i64,
    secret: String,
) -> Result<(), String> {
    if secret.is_empty() {
        return Err(invalid_args("密码不能为空"));
    }
    state.save_remote_credential(id, &secret).await.map_err(target_error)
}

/// 该目标是否已存有可用的口令。
#[tauri::command]
pub async fn remote_has_credential(state: State<'_, Arc<Core>>, id: i64) -> Result<bool, String> {
    state.has_remote_credential(id).await.map_err(db_error)
}

/// 远程目标缩略图在 `ts_settings` 里的键名前缀；按 `protocol://host:port` 索引，
/// 与进程内会话 id 解耦，重启后仍能按目标取回上次连接截图。
const REMOTE_THUMB_KEY_PREFIX: &str = "remote.thumb.";

/// 单张缩略图 data URL 的字符上限：640x360 JPEG 通常几十 KB，1.5M 字符足够覆盖。
const REMOTE_THUMB_MAX_CHARS: usize = 1_500_000;

/// 键名最大长度：够放 IPv6/域名与端口，又防止异常长键污染设置表。
const REMOTE_THUMB_MAX_KEY_CHARS: usize = 256;

/// 远程目标 TCP 延迟探测并发上限：避免列表目标较多时瞬间建出过多半开连接。
const MAX_PING_CONCURRENCY: usize = 6;

/// 单次 TCP 端口延迟探测超时（毫秒）。
const REMOTE_PING_TIMEOUT_MS: u64 = 1_500;

/// 单条远程目标的 TCP 端口延迟探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetPingResult {
    /// 远程目标主键。
    pub target_id: i64,
    /// TCP 握手耗时（毫秒）；超时或不可达时为 `None`。
    pub rtt_ms: Option<u32>,
    /// 端口是否可达。
    pub reachable: bool,
}

/// 并发探测所有已保存 SSH / RDP 目标的 TCP 往返延迟（仅建连即断，不触发认证日志）。
#[tauri::command]
pub async fn remote_ping_targets(
    state: State<'_, Arc<Core>>,
) -> Result<Vec<TargetPingResult>, String> {
    let targets = state.list_remote_targets().await.map_err(db_error)?;
    let semaphore = Arc::new(Semaphore::new(MAX_PING_CONCURRENCY));
    let mut handles = Vec::with_capacity(targets.len());

    for target in targets {
        let permit_pool = Arc::clone(&semaphore);
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = permit_pool.acquire_owned().await else {
                return TargetPingResult { target_id: target.id, rtt_ms: None, reachable: false };
            };
            let started = Instant::now();
            let probe = timeout(
                Duration::from_millis(REMOTE_PING_TIMEOUT_MS),
                TcpStream::connect((target.host.as_str(), target.port)),
            )
            .await;
            match probe {
                Ok(Ok(_stream)) => {
                    let elapsed = started.elapsed().as_millis();
                    let rtt_ms = u32::try_from(elapsed).unwrap_or(u32::MAX).max(1);
                    TargetPingResult { target_id: target.id, rtt_ms: Some(rtt_ms), reachable: true }
                }
                _ => TargetPingResult { target_id: target.id, rtt_ms: None, reachable: false },
            }
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(item) = handle.await {
            results.push(item);
        }
    }
    Ok(results)
}

/// 校验缩略图键并拼上设置表前缀（支持 `ssh://`、`rdp://` 与 `agent://`）。
fn thumb_setting_key(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    let valid_prefix = trimmed.starts_with("ssh://")
        || trimmed.starts_with("rdp://")
        || trimmed.starts_with("agent://");
    if trimmed.is_empty() || trimmed.len() > REMOTE_THUMB_MAX_KEY_CHARS || !valid_prefix {
        return Err(invalid_args("缩略图键必须是 ssh://、rdp:// 或 agent:// 开头"));
    }
    Ok(format!("{REMOTE_THUMB_KEY_PREFIX}{trimmed}"))
}

/// 校验缩略图必须是图片 data URL 且不超过大小上限。
fn validate_thumb_data_url(data_url: &str) -> Result<(), String> {
    if !data_url.starts_with("data:image/") {
        return Err(invalid_args("缩略图必须是 data:image/ 开头的图片"));
    }
    if data_url.len() > REMOTE_THUMB_MAX_CHARS {
        return Err(invalid_args("缩略图数据超过大小上限"));
    }
    Ok(())
}

/// 保存某远程目标的最近一次连接缩略图（data URL，写入本地设置表）。
#[tauri::command]
pub async fn remote_thumb_save(
    state: State<'_, Arc<Core>>,
    key: String,
    data_url: String,
) -> Result<(), String> {
    let setting_key = thumb_setting_key(&key)?;
    validate_thumb_data_url(&data_url)?;
    state.db.settings().set(&setting_key, &data_url).await.map_err(db_error)
}

/// 读取某远程目标上次保存的连接缩略图；没有时返回 `None`。
#[tauri::command]
pub async fn remote_thumb_get(
    state: State<'_, Arc<Core>>,
    key: String,
) -> Result<Option<String>, String> {
    let setting_key = thumb_setting_key(&key)?;
    state.db.settings().get(&setting_key).await.map_err(db_error)
}

#[cfg(test)]
mod thumb_tests {
    use super::*;

    /// 键必须带协议前缀，非法键直接拒绝。
    #[test]
    fn thumb_setting_key_requires_protocol_prefix() {
        assert_eq!(
            thumb_setting_key("rdp://10.0.0.5:3389").unwrap(),
            "remote.thumb.rdp://10.0.0.5:3389"
        );
        assert_eq!(thumb_setting_key("ssh://host:22").unwrap(), "remote.thumb.ssh://host:22");
        assert_eq!(thumb_setting_key("agent://0000002a").unwrap(), "remote.thumb.agent://0000002a");
        assert!(thumb_setting_key("").is_err());
        assert!(thumb_setting_key("10.0.0.5:3389").is_err());
        assert!(thumb_setting_key(&format!("rdp://{}:3389", "a".repeat(300))).is_err());
    }

    /// data URL 必须是图片且受长度上限约束。
    #[test]
    fn validate_thumb_data_url_checks_prefix_and_size() {
        assert!(validate_thumb_data_url("data:image/jpeg;base64,AAAA").is_ok());
        assert!(validate_thumb_data_url("data:text/plain;base64,AAAA").is_err());
        assert!(
            validate_thumb_data_url(&format!(
                "data:image/jpeg;base64,{}",
                "A".repeat(REMOTE_THUMB_MAX_CHARS)
            ))
            .is_err()
        );
    }
}
