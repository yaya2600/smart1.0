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

use serde::{Deserialize, Serialize};
use smartlink_app::Core;
use smartlink_core::database::TeamserverError;
use smartlink_core::remote::targets::{parse_protocol, protocol_as_str};
use smartlink_core::remote::{RemoteTarget, RemoteTargetDraft};
use tauri::State;

/// 数据库错误统一前缀：前端按首个冒号前的内容分支。
fn db_error(error: TeamserverError) -> String {
    format!("DATABASE: 读写远程配置失败：{error}")
}

/// 参数校验失败统一前缀。
fn invalid_args(reason: &str) -> String {
    format!("INVALID_ARGS: {reason}")
}

/// 目标不存在统一前缀：前端可以据此把列表刷新一次。
fn not_found(id: i64) -> String {
    format!("NOT_FOUND: 远程目标 {id} 不存在")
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
    let targets = state.remote_targets.list().await.map_err(db_error)?;
    Ok(targets.into_iter().map(TargetView::from).collect())
}

/// 新建目标；`secret` 非空时先写保险箱再把引用落到目标上。
///
/// 约定：`Some("")` 视为“这次没填密码”，与 `None` 等价；不 trim，
/// 因为空格可能是密码的一部分。
#[tauri::command]
pub async fn remote_create_target(
    state: State<'_, Arc<Core>>,
    draft: DraftInput,
    secret: Option<String>,
) -> Result<i64, String> {
    let draft = draft.into_draft()?;
    let credential_ref = match secret.as_deref().filter(|value| !value.is_empty()) {
        Some(plain) => Some(state.remote_vault.put(plain).await.map_err(db_error)?),
        None => None,
    };
    let created = state.remote_targets.create(&draft, credential_ref.as_deref()).await;
    match created {
        Ok(id) => Ok(id),
        Err(error) => {
            // 目标没写进去，刚落的凭据就是孤儿：顺手清掉再报错，
            // 避免保险箱里堆一堆找不到引用方的密文。
            if let Some(reference) = credential_ref {
                let _ = state.remote_vault.delete(&reference).await;
            }
            Err(db_error(error))
        }
    }
}

/// 覆盖目标的可编辑字段；不动凭据与“最近使用”时间。
#[tauri::command]
pub async fn remote_update_target(
    state: State<'_, Arc<Core>>,
    id: i64,
    draft: DraftInput,
) -> Result<(), String> {
    let draft = draft.into_draft()?;
    // 先确认存在：仓储的 update 对 0 行只报内部错误，这里给前端一句可用的提示。
    if state.remote_targets.get(id).await.map_err(db_error)?.is_none() {
        return Err(not_found(id));
    }
    state.remote_targets.update(id, &draft).await.map_err(db_error)
}

/// 删除目标并连带删除它的凭据。
///
/// 先删凭据再删目标：凭据删除失败时目标仍完整（引用未失效），
/// 调用方可以重试；反过来则可能留下指向空凭据的悬空引用。
#[tauri::command]
pub async fn remote_delete_target(state: State<'_, Arc<Core>>, id: i64) -> Result<(), String> {
    let existing = state.remote_targets.get(id).await.map_err(db_error)?;
    if let Some(reference) = existing.as_ref().and_then(|target| target.credential_ref.clone()) {
        state.remote_vault.delete(&reference).await.map_err(db_error)?;
    }
    state.remote_targets.delete(id).await.map_err(db_error)
}

/// 保存 / 替换一个目标的口令。
///
/// 新凭据落库成功后才替换指针；旧引用若存在且与新引用不同，随即删除，
/// 防止“改密码”在保险箱里越积越多。
#[tauri::command]
pub async fn remote_save_credential(
    state: State<'_, Arc<Core>>,
    id: i64,
    secret: String,
) -> Result<(), String> {
    if secret.is_empty() {
        return Err(invalid_args("密码不能为空"));
    }
    let existing = state.remote_targets.get(id).await.map_err(db_error)?;
    let Some(existing) = existing else {
        return Err(not_found(id));
    };
    let previous = existing.credential_ref;
    let reference = state.remote_vault.put(&secret).await.map_err(db_error)?;
    if let Err(error) = state.remote_targets.set_credential_ref(id, Some(&reference)).await {
        // 指针没改成功：删掉刚写的密文，调用方重试即可，不产生孤儿。
        let _ = state.remote_vault.delete(&reference).await;
        return Err(db_error(error));
    }
    if let Some(old) = previous.filter(|old| old != &reference) {
        // 旧密文删不掉不影响本次保存结果，但会留下垃圾，记一条警告便于排查。
        if let Err(error) = state.remote_vault.delete(&old).await {
            tracing::warn!(target: "smartlink_remote", %error, "旧远程凭据清理失败");
        }
    }
    Ok(())
}

/// 该目标是否已存有可用的口令。
#[tauri::command]
pub async fn remote_has_credential(state: State<'_, Arc<Core>>, id: i64) -> Result<bool, String> {
    let existing = state.remote_targets.get(id).await.map_err(db_error)?;
    let Some(reference) = existing.and_then(|target| target.credential_ref) else {
        return Ok(false);
    };
    state.remote_vault.exists(&reference).await.map_err(db_error)
}
