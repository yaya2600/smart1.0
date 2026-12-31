//! 远程目标簿与凭据保险箱的多表编排（收口在 `Core`，避免 L5 直接编排双表回滚）。
//!
//! 关键不变式：
//! - 新建目标时先落凭据再落目标，目标落库失败则顺手清理孤儿密文；
//! - 删除目标时先删凭据再删目标，避免凭据删除失败留下悬空引用；
//! - 替换凭据时先写新密文再换指针，换指针失败删新密文，换成功后再删旧密文。

use smartlink_core::database::TeamserverError;
use smartlink_core::remote::targets::protocol_as_str;
use smartlink_core::remote::{REMOTE_LOG_TARGET, RemoteTarget, RemoteTargetDraft};
use tracing::warn;

use super::Core;

/// 远程目标缩略图在 `ts_settings` 里的键名前缀，按 `protocol://host:port` 索引。
const REMOTE_THUMB_KEY_PREFIX: &str = "remote.thumb.";

/// 拼出远程目标缩略图键；与前端 `remoteThumbKey` 及 Tauri 缩略图命令保持同一格式。
fn remote_thumb_key(
    protocol: smartlink_core::remote::RemoteProtocol,
    host: &str,
    port: u16,
) -> String {
    format!("{REMOTE_THUMB_KEY_PREFIX}{}://{host}:{port}", protocol_as_str(protocol))
}

/// 忽略清理失败并告警：缩略图只是缓存，不应阻塞目标修改或删除。
async fn delete_thumb_key(core: &Core, key: &str) {
    if let Err(error) = core.db.settings().delete(key).await {
        warn!(target: REMOTE_LOG_TARGET, %error, "远程目标缩略图缓存清理失败");
    }
}

/// 远程目标与凭据编排错误。
#[derive(Debug, thiserror::Error)]
pub enum RemoteTargetError {
    /// 指定 ID 的远程目标不存在。
    #[error("远程目标 {0} 不存在")]
    NotFound(i64),
    /// 底层 SQLite / 凭据保险箱读写失败。
    #[error("{0}")]
    Database(#[from] TeamserverError),
}

impl Core {
    /// 列出全部远程目标；已用过的排在前面，从未用过的沉底。
    pub async fn list_remote_targets(&self) -> Result<Vec<RemoteTarget>, TeamserverError> {
        self.remote_targets.list().await
    }

    /// 按主键读取单个远程目标；不存在返回 `Ok(None)`。
    pub async fn get_remote_target(
        &self,
        id: i64,
    ) -> Result<Option<RemoteTarget>, TeamserverError> {
        self.remote_targets.get(id).await
    }

    /// 新建远程目标；`secret` 非空时先写保险箱再挂指针，目标落库失败则清理孤儿密文。
    pub async fn create_remote_target(
        &self,
        draft: &RemoteTargetDraft,
        secret: Option<&str>,
    ) -> Result<i64, TeamserverError> {
        let credential_ref = match secret.filter(|value| !value.is_empty()) {
            Some(plain) => Some(self.remote_vault.put(plain).await?),
            None => None,
        };
        match self.remote_targets.create(draft, credential_ref.as_deref()).await {
            Ok(id) => Ok(id),
            Err(error) => {
                if let Some(reference) = credential_ref {
                    let _ = self.remote_vault.delete(&reference).await;
                }
                Err(error)
            }
        }
    }

    /// 覆盖目标的可编辑字段；不动凭据与最近使用时间。
    ///
    /// 当 `protocol` / `host` / `port` 变化时顺手清理旧键缩略图，避免残留脏缓存。
    pub async fn update_remote_target(
        &self,
        id: i64,
        draft: &RemoteTargetDraft,
    ) -> Result<(), RemoteTargetError> {
        let existing = self.remote_targets.get(id).await?.ok_or(RemoteTargetError::NotFound(id))?;
        let previous_thumb_key = remote_thumb_key(existing.protocol, &existing.host, existing.port);
        self.remote_targets.update(id, draft).await?;
        let next_thumb_key = remote_thumb_key(draft.protocol, &draft.host, draft.port);
        if previous_thumb_key != next_thumb_key {
            delete_thumb_key(self, &previous_thumb_key).await;
        }
        Ok(())
    }

    /// 删除目标并连带删除其凭据与缩略图缓存（先删凭据再删目标，防止凭据失败留下悬空引用）。
    pub async fn delete_remote_target(&self, id: i64) -> Result<(), TeamserverError> {
        let existing = self.remote_targets.get(id).await?;
        let thumb_key = existing
            .as_ref()
            .map(|target| remote_thumb_key(target.protocol, &target.host, target.port));
        if let Some(reference) = existing.and_then(|target| target.credential_ref) {
            self.remote_vault.delete(&reference).await?;
        }
        self.remote_targets.delete(id).await?;
        if let Some(key) = thumb_key {
            delete_thumb_key(self, &key).await;
        }
        Ok(())
    }

    /// 保存或替换目标口令：新凭据落库并替换指针后再删旧密文，换指针失败回滚新密文。
    pub async fn save_remote_credential(
        &self,
        id: i64,
        secret: &str,
    ) -> Result<(), RemoteTargetError> {
        let existing = self.remote_targets.get(id).await?.ok_or(RemoteTargetError::NotFound(id))?;
        let previous = existing.credential_ref;
        let reference = self.remote_vault.put(secret).await?;
        if let Err(error) = self.remote_targets.set_credential_ref(id, Some(&reference)).await {
            let _ = self.remote_vault.delete(&reference).await;
            return Err(RemoteTargetError::Database(error));
        }
        if let Some(old) = previous.filter(|old| old != &reference)
            && let Err(error) = self.remote_vault.delete(&old).await
        {
            warn!(target: REMOTE_LOG_TARGET, %error, "旧远程凭据清理失败");
        }
        Ok(())
    }

    /// 检查该目标是否已存有可用的口令。
    pub async fn has_remote_credential(&self, id: i64) -> Result<bool, TeamserverError> {
        let existing = self.remote_targets.get(id).await?;
        let Some(reference) = existing.and_then(|target| target.credential_ref) else {
            return Ok(false);
        };
        self.remote_vault.exists(&reference).await
    }
}

#[cfg(test)]
mod tests {
    use smartlink_core::remote::RemoteProtocol;

    use super::*;

    fn sample_draft(host: &str) -> RemoteTargetDraft {
        RemoteTargetDraft {
            protocol: RemoteProtocol::Rdp,
            host: host.to_owned(),
            port: 3389,
            username: "Administrator".to_owned(),
            title: "测试主机".to_owned(),
        }
    }

    #[tokio::test]
    async fn remote_target_and_credential_lifecycle_cleans_old_vault_entries() {
        let core = Core::new_for_test().await;
        let id = core
            .create_remote_target(&sample_draft("10.0.0.1"), Some("pass-1"))
            .await
            .expect("创建目标应成功");
        assert!(core.has_remote_credential(id).await.expect("查询凭据"));

        let initial_ref = core
            .remote_targets
            .get(id)
            .await
            .expect("读取目标")
            .expect("目标应存在")
            .credential_ref
            .expect("应绑定凭据引用");

        // 更换口令后，新引用可用，旧引用必须从保险箱清理。
        core.save_remote_credential(id, "pass-2").await.expect("替换口令应成功");
        let new_ref = core
            .remote_targets
            .get(id)
            .await
            .expect("读取目标")
            .expect("目标应存在")
            .credential_ref
            .expect("应绑定新凭据引用");
        assert_ne!(initial_ref, new_ref);
        assert!(!core.remote_vault.exists(&initial_ref).await.expect("查旧引用"));
        assert!(core.remote_vault.exists(&new_ref).await.expect("查新引用"));

        // 删除目标后，保险箱里的凭据也应一并清理。
        core.delete_remote_target(id).await.expect("删除目标应成功");
        assert!(!core.remote_vault.exists(&new_ref).await.expect("查删除后引用"));
        assert!(matches!(
            core.update_remote_target(id, &sample_draft("10.0.0.2")).await,
            Err(RemoteTargetError::NotFound(missing)) if missing == id
        ));
    }

    #[tokio::test]
    async fn update_and_delete_clean_remote_thumbnail_cache() {
        let core = Core::new_for_test().await;
        let id =
            core.create_remote_target(&sample_draft("10.0.0.1"), None).await.expect("创建目标");
        let old_key = "remote.thumb.rdp://10.0.0.1:3389";
        let new_key = "remote.thumb.rdp://10.0.0.2:3389";
        core.db.settings().set(old_key, "data:image/jpeg;base64,AAAA").await.expect("写入旧缩略图");

        core.update_remote_target(id, &sample_draft("10.0.0.2")).await.expect("修改地址应成功");
        assert!(core.db.settings().get(old_key).await.expect("读旧缩略图").is_none());
        core.db.settings().set(new_key, "data:image/jpeg;base64,BBBB").await.expect("写入新缩略图");

        core.delete_remote_target(id).await.expect("删除目标应成功");
        assert!(core.db.settings().get(new_key).await.expect("读新缩略图").is_none());
    }
}
