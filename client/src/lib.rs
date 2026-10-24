//! 【已废弃 / DEPRECATED】egui 旧操作员客户端。
//!
//! 替代品是仓库根目录下的 `master/`（Tauri 2 + React/TS），它连接同一个独立
//! teamserver（`red-cell` 二进制），功能已覆盖会话、终端、文件、屏幕流等全部页面。
//! 本 crate 只保留只读参考，不再新增功能、不再修 UI 缺陷；等 master 完成一轮
//! 真机 Tauri 验收后整目录物理删除。详见 `client/README.md`。
//! Public client crate API used by integration tests and shared binary modules.

pub mod known_servers;
pub mod local_config;
pub mod logging;
pub mod login;

#[cfg(test)]
mod tests {
    #[test]
    fn crate_root_exposes_local_config_module() {
        let _cfg = crate::local_config::LocalConfig::default();
    }

    #[test]
    fn crate_root_exposes_logging_module() {
        let cfg = crate::local_config::LocalConfig::default();
        let _dir = crate::logging::resolve_log_dir(&cfg);
    }

    #[test]
    fn crate_root_exposes_login_module() {
        let cfg = crate::local_config::LocalConfig::default();
        let _state = crate::login::LoginState::new("wss://localhost:40056", &cfg);
    }

    #[test]
    fn crate_root_exposes_known_servers_module() {
        let store = crate::known_servers::KnownServersStore::default();
        assert!(store.is_empty());
    }
}
