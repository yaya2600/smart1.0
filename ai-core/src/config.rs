//! 配置解析：服务地址、API token、超时与证书指纹。
//!
//! 优先级从高到低，与 `red-cell-cli` 的解析顺序一致：
//! 1. 调用方显式传入（MCP 的 `--server` / `--token` / `--timeout`）；
//! 2. 环境变量 `RED_CELL_SERVER` / `RED_CELL_TOKEN`（兼容 `RC_*`）；
//! 3. 当前目录向上查找的 `.red-cell-cli.toml`；
//! 4. 用户级 `~/.config/red-cell-cli/config.toml`。
//!
//! 空字符串按“未设置”处理，避免 `export RC_TOKEN=` 把 token 悄悄变成空串。

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// 默认请求超时，单位秒。与 `client-cli` 的默认值一致。
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
/// 服务地址环境变量。
pub const ENV_SERVER: &str = "RED_CELL_SERVER";
/// API token 环境变量。
pub const ENV_TOKEN: &str = "RED_CELL_TOKEN";
/// 兼容 `red-cell-cli` 的服务地址环境变量。
pub const ENV_SERVER_LEGACY: &str = "RC_SERVER";
/// 兼容 `red-cell-cli` 的 API token 环境变量。
pub const ENV_TOKEN_LEGACY: &str = "RC_TOKEN";
/// 证书指纹环境变量：自签 teamserver 必填，口径与 `client-cli --cert-fingerprint` 一致。
pub const ENV_CERT_FINGERPRINT: &str = "RED_CELL_CERT_FINGERPRINT";
/// 兼容 `red-cell-cli` 的证书指纹环境变量。
pub const ENV_CERT_FINGERPRINT_LEGACY: &str = "RC_CERT_FINGERPRINT";
/// 当前目录向上查找的本地配置文件名。
pub const LOCAL_CONFIG_FILE_NAME: &str = ".red-cell-cli.toml";
/// 用户级配置目录名。
pub const GLOBAL_CONFIG_DIR_NAME: &str = "red-cell-cli";
/// 用户级配置文件名。
pub const GLOBAL_CONFIG_FILE_NAME: &str = "config.toml";

/// 解析完成、可直接用于发请求的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// teamserver 基地址，已去掉首尾空白与尾部 `/`（例如 `https://1.2.3.4:50000`）。
    pub server: String,
    /// REST API token，放进 `x-api-key` 请求头。
    pub token: String,
    /// HTTP 请求超时，单位秒；必须大于 0。
    pub timeout_secs: u64,
    /// SHA-256 证书指纹（十六进制，可带冒号）。
    ///
    /// 配了就走"叶子证书指纹固定"（自签 teamserver 用），不配才回落到系统根证书校验。
    pub cert_fingerprint: Option<String>,
}

/// 调用方显式覆盖项，通常来自 MCP 进程的命令行参数。
#[derive(Debug, Clone, Default)]
pub struct ConfigOverrides {
    /// 显式指定的服务地址。
    pub server: Option<String>,
    /// 显式指定的 API token。
    pub token: Option<String>,
    /// 显式指定的请求超时（秒）。
    pub timeout_secs: Option<u64>,
}

/// 配置文件里认识的字段。
///
/// 与 `client-cli` 的 `.red-cell-cli.toml` 同构；多出来的字段（比如
/// `ca_cert`）被 serde 默认忽略，保证同一个文件两边都能读。
#[derive(Debug, Clone, Default, Deserialize)]
struct FileConfig {
    server: Option<String>,
    token: Option<String>,
    timeout: Option<u64>,
    cert_fingerprint: Option<String>,
}

/// 配置解析失败。
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// 所有来源都没给出服务地址。
    #[error("缺少服务地址：请传 --server、设置 RED_CELL_SERVER，或在配置文件里写 server")]
    MissingServer,
    /// 所有来源都没给出 API token。
    #[error("缺少 API token：请传 --token、设置 RED_CELL_TOKEN，或在配置文件里写 token")]
    MissingToken,
    /// 超时被显式配成 0，会导致每个请求立刻超时。
    #[error("超时时间必须大于 0 秒")]
    InvalidTimeout,
    /// 配置文件存在但读不出来。
    #[error("读取配置文件失败 {path}: {source}")]
    Read {
        /// 出问题的配置文件路径。
        path: PathBuf,
        /// 底层 I/O 错误。
        source: std::io::Error,
    },
    /// 配置文件存在但不是合法 TOML。
    #[error("解析配置文件失败 {path}: {source}")]
    Parse {
        /// 出问题的配置文件路径。
        path: PathBuf,
        /// TOML 解析错误。
        source: Box<toml::de::Error>,
    },
}

/// 从环境变量与配置文件解析出最终配置。
pub fn resolve(overrides: ConfigOverrides) -> Result<Config, ConfigError> {
    let env_server = first_non_empty_env(&[ENV_SERVER, ENV_SERVER_LEGACY]);
    let env_token = first_non_empty_env(&[ENV_TOKEN, ENV_TOKEN_LEGACY]);
    let env_cert = first_non_empty_env(&[ENV_CERT_FINGERPRINT, ENV_CERT_FINGERPRINT_LEGACY]);
    // 拿不到工作目录时退化成相对路径，向上查找会只查当前点，属于可接受的降级。
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let file = load_discovered(&cwd, global_config_path().as_deref())?;
    merge(overrides, env_server.as_deref(), env_token.as_deref(), env_cert.as_deref(), &file)
}

/// 返回用户级配置文件路径：`~/.config/red-cell-cli/config.toml`。
#[must_use]
pub fn global_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join(GLOBAL_CONFIG_DIR_NAME).join(GLOBAL_CONFIG_FILE_NAME))
}

/// 先向上查找本地配置，找不到再退回用户级配置。
fn load_discovered(cwd: &Path, global: Option<&Path>) -> Result<FileConfig, ConfigError> {
    // 用户级配置在全新机器上通常不存在：不存在就当空配置，
    // 不能把“文件缺失”当成读取失败，否则 MCP 在干净环境里永远起不来。
    let global = global.filter(|path| path.is_file());
    match find_local_config(cwd).or_else(|| global.map(Path::to_path_buf)) {
        Some(path) => load_file(&path),
        None => Ok(FileConfig::default()),
    }
}

/// 从 `start` 开始逐级向上查找 `.red-cell-cli.toml`。
fn find_local_config(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        let candidate = current.join(LOCAL_CONFIG_FILE_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        if !current.pop() {
            return None;
        }
    }
}

/// 读取并解析一个配置文件。调用方保证路径存在。
fn load_file(path: &Path) -> Result<FileConfig, ConfigError> {
    let content = std::fs::read_to_string(path)
        .map_err(|source| ConfigError::Read { path: path.to_path_buf(), source })?;
    toml::from_str(&content)
        .map_err(|source| ConfigError::Parse { path: path.to_path_buf(), source: Box::new(source) })
}

/// 按“显式覆盖 > 环境变量 > 配置文件 > 默认值”合并。
fn merge(
    overrides: ConfigOverrides,
    env_server: Option<&str>,
    env_token: Option<&str>,
    env_cert_fingerprint: Option<&str>,
    file: &FileConfig,
) -> Result<Config, ConfigError> {
    let server = overrides
        .server
        .or_else(|| env_server.map(str::to_owned))
        .or_else(|| file.server.clone())
        .ok_or(ConfigError::MissingServer)?;
    let server = server.trim().trim_end_matches('/').to_owned();
    if server.is_empty() {
        return Err(ConfigError::MissingServer);
    }

    let token = overrides
        .token
        .or_else(|| env_token.map(str::to_owned))
        .or_else(|| file.token.clone())
        .ok_or(ConfigError::MissingToken)?;
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(ConfigError::MissingToken);
    }

    let timeout_secs = overrides.timeout_secs.or(file.timeout).unwrap_or(DEFAULT_TIMEOUT_SECS);
    if timeout_secs == 0 {
        return Err(ConfigError::InvalidTimeout);
    }

    // 证书指纹只影响 TLS 校验，不参与必填判断：没配就是“用系统根证书”。
    let cert_fingerprint = env_cert_fingerprint
        .map(str::to_owned)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| file.cert_fingerprint.clone());

    Ok(Config { server, token, timeout_secs, cert_fingerprint })
}

/// 按顺序取第一个非空环境变量。
fn first_non_empty_env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Some(value),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 写一个临时配置文件，返回 (目录句柄, 文件路径)。
    fn write_config(content: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCAL_CONFIG_FILE_NAME);
        std::fs::write(&path, content).unwrap();
        (dir, path)
    }

    fn empty_file() -> FileConfig {
        FileConfig::default()
    }

    #[test]
    fn override_wins_over_env_and_file() {
        let file = FileConfig {
            server: Some("https://from-file".to_owned()),
            token: Some("file-token".to_owned()),
            timeout: Some(5),
            cert_fingerprint: None,
        };
        let config = merge(
            ConfigOverrides {
                server: Some("https://from-flag".to_owned()),
                token: Some("flag-token".to_owned()),
                timeout_secs: Some(9),
            },
            Some("https://from-env"),
            Some("env-token"),
            None,
            &file,
        )
        .unwrap();
        assert_eq!(config.server, "https://from-flag");
        assert_eq!(config.token, "flag-token");
        assert_eq!(config.timeout_secs, 9);
    }

    #[test]
    fn env_wins_over_file() {
        let file = FileConfig {
            server: Some("https://from-file".to_owned()),
            token: Some("file-token".to_owned()),
            timeout: Some(5),
            cert_fingerprint: None,
        };
        let config = merge(
            ConfigOverrides::default(),
            Some("https://from-env"),
            Some("env-token"),
            None,
            &file,
        )
        .unwrap();
        assert_eq!(config.server, "https://from-env");
        assert_eq!(config.token, "env-token");
        // 环境变量没给超时，仍应回落到配置文件。
        assert_eq!(config.timeout_secs, 5);
    }

    #[test]
    fn file_is_used_when_env_missing() {
        let file = FileConfig {
            server: Some("https://from-file".to_owned()),
            token: Some("file-token".to_owned()),
            timeout: None,
            cert_fingerprint: Some("ab".repeat(32)),
        };
        let config = merge(ConfigOverrides::default(), None, None, None, &file).unwrap();
        assert_eq!(config.server, "https://from-file");
        assert_eq!(config.token, "file-token");
        assert_eq!(config.timeout_secs, DEFAULT_TIMEOUT_SECS);
        assert_eq!(config.cert_fingerprint, Some("ab".repeat(32)));
    }

    #[test]
    fn env_cert_fingerprint_wins_over_file() {
        // 环境变量给的指纹必须压过配置文件，否则运维改密码/换证书时容易连错机器。
        let file = FileConfig {
            server: Some("https://from-file".to_owned()),
            token: Some("file-token".to_owned()),
            timeout: None,
            cert_fingerprint: Some("cd".repeat(32)),
        };
        let config =
            merge(ConfigOverrides::default(), None, None, Some("ef".repeat(32).as_str()), &file)
                .unwrap();
        assert_eq!(config.cert_fingerprint, Some("ef".repeat(32)));
    }

    #[test]
    fn trailing_slash_is_removed() {
        let config = merge(
            ConfigOverrides {
                server: Some("  https://host:50000/  ".to_owned()),
                token: Some("t".to_owned()),
                timeout_secs: None,
            },
            None,
            None,
            None,
            &empty_file(),
        )
        .unwrap();
        assert_eq!(config.server, "https://host:50000");
    }

    #[test]
    fn missing_server_is_reported() {
        let error = merge(ConfigOverrides::default(), None, None, None, &empty_file()).unwrap_err();
        assert!(matches!(error, ConfigError::MissingServer));
    }

    #[test]
    fn missing_token_is_reported() {
        let error = merge(
            ConfigOverrides {
                server: Some("https://host".to_owned()),
                token: None,
                timeout_secs: None,
            },
            None,
            None,
            None,
            &empty_file(),
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::MissingToken));
    }

    #[test]
    fn blank_token_from_file_counts_as_missing() {
        let file = FileConfig {
            server: Some("https://host".to_owned()),
            token: Some("   ".to_owned()),
            timeout: None,
            cert_fingerprint: None,
        };
        let error = merge(ConfigOverrides::default(), None, None, None, &file).unwrap_err();
        assert!(matches!(error, ConfigError::MissingToken));
    }

    #[test]
    fn zero_timeout_is_rejected() {
        let error = merge(
            ConfigOverrides {
                server: Some("https://host".to_owned()),
                token: Some("t".to_owned()),
                timeout_secs: Some(0),
            },
            None,
            None,
            None,
            &empty_file(),
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::InvalidTimeout));
    }

    #[test]
    fn find_local_config_walks_up_to_parent() {
        let (dir, expected) = write_config("server = \"https://host\"\ntoken = \"t\"\n");
        let nested = dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(find_local_config(&nested), Some(expected));
    }

    #[test]
    fn find_local_config_returns_none_without_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find_local_config(dir.path()).is_none());
    }

    #[test]
    fn load_discovered_reads_local_file() {
        let (dir, _path) = write_config("server = \"https://local\"\ntoken = \"local-token\"\n");
        let file = load_discovered(dir.path(), None).unwrap();
        assert_eq!(file.server.as_deref(), Some("https://local"));
        assert_eq!(file.token.as_deref(), Some("local-token"));
    }

    #[test]
    fn load_discovered_falls_back_to_global() {
        let local_dir = tempfile::tempdir().unwrap();
        let global_dir = tempfile::tempdir().unwrap();
        let global_path = global_dir.path().join(GLOBAL_CONFIG_FILE_NAME);
        std::fs::write(&global_path, "server = \"https://global\"\ntoken = \"global-token\"\n")
            .unwrap();
        let file = load_discovered(local_dir.path(), Some(&global_path)).unwrap();
        assert_eq!(file.server.as_deref(), Some("https://global"));
    }

    #[test]
    fn load_discovered_prefers_local_over_global() {
        let (local_dir, _local_path) =
            write_config("server = \"https://local\"\ntoken = \"local-token\"\n");
        let global_dir = tempfile::tempdir().unwrap();
        let global_path = global_dir.path().join(GLOBAL_CONFIG_FILE_NAME);
        std::fs::write(&global_path, "server = \"https://global\"\ntoken = \"global-token\"\n")
            .unwrap();
        let file = load_discovered(local_dir.path(), Some(&global_path)).unwrap();
        assert_eq!(file.server.as_deref(), Some("https://local"));
    }

    #[test]
    fn load_discovered_without_any_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let file = load_discovered(dir.path(), None).unwrap();
        assert!(file.server.is_none());
    }

    #[test]
    fn load_discovered_missing_global_file_returns_default() {
        // 用户级配置文件不存在（全新机器）时不能报错。
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-created").join(GLOBAL_CONFIG_FILE_NAME);
        let file = load_discovered(dir.path(), Some(&missing)).unwrap();
        assert!(file.server.is_none());
    }

    #[test]
    fn malformed_toml_is_reported_with_path() {
        let (dir, path) = write_config("server = [not valid");
        let error = load_discovered(dir.path(), None).unwrap_err();
        match error {
            ConfigError::Parse { path: reported, .. } => assert_eq!(reported, path),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let (dir, _path) =
            write_config("server = \"https://host\"\ntoken = \"t\"\nca_cert = \"/tmp/ca.pem\"\n");
        let file = load_discovered(dir.path(), None).unwrap();
        assert_eq!(file.server.as_deref(), Some("https://host"));
    }
}
