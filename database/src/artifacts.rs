//! 载荷产物的磁盘存储。
//!
//! 产物不再作为 BLOB 写进 `ts_payload_builds`，而是落到
//! `<数据目录>/artifacts/<库名>/<构建 id><扩展名>`；数据库只保留路径与 SHA-256。
//! 这样 SQLite 文件体积只随「记录条数」增长，不随产物大小增长，
//! 备份、VACUUM、页面读取都不会再搬运几十 MB 的二进制块。
//!
//! 每个库独占一个子目录：多个 profile 共用一个目录时，删除一条记录无法判断
//! 文件是否还被别的库引用，清理只能保守，时间一长必然出现「库里有记录、
//! 盘上没有文件」或反向的孤儿文件。按库隔离后，本目录只服务本库，
//! 启动清扫可以放心删掉没有任何记录引用的文件。

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// 产物目录名，位于数据库所在目录之下（与 `loot/` 同级）。
const ARTIFACTS_SUBDIR: &str = "artifacts";

/// 载荷产物的磁盘仓储。
#[derive(Clone, Debug)]
pub struct ArtifactStore {
    /// 产物目录的绝对路径。
    dir: PathBuf,
}

impl ArtifactStore {
    /// 以数据库目录与库名为根创建仓储：`<数据目录>/artifacts/<库名>/`。
    ///
    /// 目录本身在首次写入时才创建，没构建过载荷的库不会留下空目录。
    #[must_use]
    pub fn new(data_dir: &Path, namespace: &str) -> Self {
        Self { dir: data_dir.join(ARTIFACTS_SUBDIR).join(namespace) }
    }

    /// 产物目录路径（日志与诊断用）。
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 由构建 id 与展示文件名推出磁盘路径。
    ///
    /// 只取展示名的扩展名，目录部分一律丢弃，避免文件名里的路径分隔符逃出产物目录。
    #[must_use]
    pub fn path_for(&self, id: &str, file_name: &str) -> PathBuf {
        let extension = Path::new(file_name)
            .extension()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .map(|value| format!(".{value}"))
            .unwrap_or_default();
        self.dir.join(format!("{id}{extension}"))
    }

    /// 原子写入产物，返回 `(磁盘路径, SHA-256 十六进制)`。
    ///
    /// 先写同目录临时文件再 rename，读者永远看不到写了一半的文件；
    /// 阻塞的文件操作放到 blocking 线程池，不占用 async runtime。
    pub async fn store(
        &self,
        id: &str,
        file_name: &str,
        bytes: &[u8],
    ) -> std::io::Result<(String, String)> {
        tokio::fs::create_dir_all(&self.dir).await?;
        let destination = self.path_for(id, file_name);
        let temp_dir = self.dir.clone();
        let payload = bytes.to_vec();
        let target = destination.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            use std::io::Write;
            let mut temp = tempfile::NamedTempFile::new_in(&temp_dir)?;
            temp.write_all(&payload)?;
            temp.persist(&target)?;
            Ok(())
        })
        .await
        .map_err(std::io::Error::other)??;
        let path = destination.to_string_lossy().into_owned();
        Ok((path, sha256_hex(bytes)))
    }

    /// 读取磁盘上的产物；文件缺失时返回 `NotFound`，由调用方决定回退策略。
    pub async fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(path).await
    }

    /// 删除产物文件；文件本就不存在时静默通过，保证删除接口幂等。
    pub async fn remove(&self, path: &str) {
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path, %error, "删除载荷产物文件失败");
            }
        }
    }
}

/// 计算字节串的 SHA-256 十六进制摘要。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn store_writes_file_and_reports_digest() {
        let dir = std::env::temp_dir().join(format!("artifact-store-{}", std::process::id()));
        let store = ArtifactStore::new(&dir, "test");
        let bytes = b"payload-bytes";
        let (path, digest) = store.store("build-1", "demon.x64.exe", bytes).await.expect("store");
        assert!(std::path::Path::new(&path).exists(), "产物文件必须落盘");
        assert_eq!(store.read(&path).await.expect("read"), bytes);
        assert_eq!(digest, sha256_hex(bytes));
        store.remove(&path).await;
        assert!(!std::path::Path::new(&path).exists(), "删除后文件必须消失");
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn path_keeps_only_extension_from_display_name() {
        let store = ArtifactStore::new(std::path::Path::new("/tmp/data"), "havoc");
        let path = store.path_for("abc", "../../evil.dll");
        assert_eq!(path.file_name().and_then(|value| value.to_str()), Some("abc.dll"));
        assert!(
            path.ends_with(std::path::Path::new("artifacts").join("havoc").join("abc.dll")),
            "产物必须落在本库独占的子目录里: {}",
            path.display()
        );
    }
}
