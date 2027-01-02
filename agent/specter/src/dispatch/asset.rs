//! Master 下发资产的进程内缓存（BOF、后续插件共用）。
//!
//! 资产按逻辑槽位名索引，内容 SHA-256 由 common 协议层校验；缓存采用 LRU
//! 淘汰，限制条目数与总字节数，避免恶意/异常下发把 agent 内存撑爆。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

use red_cell_common::asset::{ASSET_ID_LEN, AssetMessage, decode_asset};
use tracing::{info, warn};

use super::{DispatchResult, error_output_response, text_output_response};

/// 缓存最多保留的资产条目数。
const MAX_CACHED_ASSETS: usize = 32;
/// 缓存所有资产内容的总字节上限（16 MiB）。
const MAX_CACHED_BYTES: usize = 16 * 1024 * 1024;

/// 一条缓存资产。
#[derive(Clone)]
struct CachedAsset {
    /// 内容 SHA-256；用于判断同槽位是否已是同一版本。
    id: [u8; ASSET_ID_LEN],
    /// 只读内容；BOF 加载器与后续插件可共享。
    bytes: Arc<[u8]>,
}

/// 进程内资产缓存状态。
#[derive(Default)]
struct AssetStore {
    /// 槽位名 → 资产。
    entries: HashMap<String, CachedAsset>,
    /// 从旧到新的 LRU 顺序；队首是下一个被淘汰的槽位。
    order: VecDeque<String>,
    /// 当前所有资产内容的字节总数。
    total_bytes: usize,
}

impl AssetStore {
    /// 写入或替换一条资产；同槽位同哈希视为命中，不改顺序。
    fn put(&mut self, name: &str, id: [u8; ASSET_ID_LEN], data: &[u8]) -> Result<(), String> {
        if data.len() > MAX_CACHED_BYTES {
            return Err("asset exceeds cache budget".to_owned());
        }
        if let Some(existing) = self.entries.get(name)
            && existing.id == id
        {
            return Ok(());
        }
        self.remove(name);
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHED_ASSETS
                || self.total_bytes.saturating_add(data.len()) > MAX_CACHED_BYTES)
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
        let bytes: Arc<[u8]> = Arc::from(data);
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        self.entries.insert(name.to_owned(), CachedAsset { id, bytes });
        self.order.push_back(name.to_owned());
        Ok(())
    }

    /// 删除一个槽位并更新总字节数。
    fn remove(&mut self, name: &str) {
        if let Some(removed) = self.entries.remove(name) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
        }
        if let Some(position) = self.order.iter().position(|item| item == name) {
            self.order.remove(position);
        }
    }

    /// 读取资产并把它提升为最近使用；不存在时返回 `None`。
    fn get(&mut self, name: &str) -> Option<Arc<[u8]>> {
        let bytes = self.entries.get(name)?.bytes.clone();
        if let Some(position) = self.order.iter().position(|item| item == name) {
            self.order.remove(position);
        }
        self.order.push_back(name.to_owned());
        Some(bytes)
    }

    /// 只判断槽位是否存在，不改变 LRU 顺序。
    fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }
}

/// 全局资产缓存；单进程 agent 单实例使用。
static STORE: LazyLock<Mutex<AssetStore>> = LazyLock::new(|| Mutex::new(AssetStore::default()));

/// 测试构建下的内置资产：让既有单测不依赖真实 CommandAsset 往返，
/// 生产构建不会编译这些 include_bytes!。
#[cfg(test)]
fn builtin_test_asset(name: &str) -> Option<Arc<[u8]>> {
    let bytes: &'static [u8] = match name {
        "clipboard" => include_bytes!("../../bofs/clipboard/clipboard.o"),
        "fs" => include_bytes!("../../bofs/fs/fs.o"),
        "harvest" => include_bytes!("../../bofs/harvest/harvest.o"),
        "inject" => include_bytes!("../../bofs/inject/inject.o"),
        "input" => include_bytes!("../../bofs/input/input.o"),
        "proc" => include_bytes!("../../bofs/proc/proc.o"),
        "screenshot" => include_bytes!("../../bofs/screenshot/screenshot.o"),
        "kerberos" => include_bytes!("../../../../app/assets/plugins/kerberos.dll"),
        "token" => include_bytes!("../../../../app/assets/plugins/token.dll"),
        "recon" => include_bytes!("../../../../app/assets/plugins/net.dll"),
        "clip-rt" => include_bytes!("../../../../app/assets/plugins/clip-rt.dll"),
        "input-rt" => include_bytes!("../../../../app/assets/plugins/input-rt.dll"),
        "persist" => include_bytes!("../../../../app/assets/plugins/persist.dll"),
        "screen-capture" => include_bytes!("../../../../app/assets/plugins/screen-capture.dll"),
        _ => return None,
    };
    Some(Arc::from(bytes))
}

/// 取一条资产；生产构建缺失时返回明确错误，不做任何原生回退。
pub(crate) fn object(name: &str) -> Result<Arc<[u8]>, String> {
    let mut store = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(bytes) = store.get(name) {
        return Ok(bytes);
    }
    #[cfg(test)]
    if let Some(bytes) = builtin_test_asset(name) {
        return Ok(bytes);
    }
    Err(format!("asset `{name}` is not available; master must send CommandAsset Put first"))
}

/// 处理 `CommandAsset`（3020）：Put 写入缓存，Get 查询是否就位。
pub(super) fn handle_asset(payload: &[u8]) -> DispatchResult {
    match decode_asset(payload) {
        Ok(AssetMessage::Put { name, id, data }) => {
            let mut store = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match store.put(name, id, data) {
                Ok(()) => {
                    info!(asset = name, bytes = data.len(), "CommandAsset: stored");
                    text_output_response(&format!("asset `{name}` stored ({} bytes)", data.len()))
                }
                Err(message) => error_output_response(&format!("CommandAsset: {message}")),
            }
        }
        Ok(AssetMessage::Get { name }) => {
            let store = STORE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if store.contains(name) {
                text_output_response(&format!("asset `{name}` is present"))
            } else {
                #[cfg(test)]
                if builtin_test_asset(name).is_some() {
                    return text_output_response(&format!("asset `{name}` is present"));
                }
                error_output_response(&format!("asset `{name}` is missing"))
            }
        }
        Err(error) => {
            warn!(%error, "CommandAsset: invalid payload");
            error_output_response(&format!("CommandAsset: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use red_cell_common::asset::sha256_id;

    #[test]
    fn put_and_get_round_trip() {
        let mut store = AssetStore::default();
        let data = b"asset-payload";
        store.put("slot", sha256_id(data), data).expect("put");
        assert!(store.contains("slot"));
        assert_eq!(store.get("slot").as_deref(), Some(data.as_slice()));
    }

    #[test]
    fn same_hash_is_idempotent_and_changed_hash_replaces() {
        let mut store = AssetStore::default();
        store.put("slot", sha256_id(b"one"), b"one").expect("put one");
        store.put("slot", sha256_id(b"one"), b"one").expect("put one again");
        assert_eq!(store.entries.len(), 1);
        store.put("slot", sha256_id(b"two"), b"two").expect("put two");
        assert_eq!(store.get("slot").as_deref(), Some(&b"two"[..]));
    }

    #[test]
    fn lru_evicts_least_recently_used() {
        let mut store = AssetStore::default();
        for index in 0..MAX_CACHED_ASSETS {
            let name = format!("slot-{index}");
            let data = [index as u8];
            store.put(&name, sha256_id(&data), &data).expect("put");
        }
        // 访问 slot-0 让它变成最近使用，再插入一个条目应淘汰 slot-1。
        assert!(store.get("slot-0").is_some());
        let newest = [255u8];
        store.put("new", sha256_id(&newest), &newest).expect("put new");
        assert!(store.contains("slot-0"));
        assert!(!store.contains("slot-1"));
        assert!(store.contains("new"));
    }

    #[test]
    fn missing_asset_returns_error() {
        let error = object("definitely-missing-asset").expect_err("must fail");
        assert!(error.contains("not available"), "unexpected error: {error}");
    }
}
