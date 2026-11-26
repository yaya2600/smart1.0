//! SSH exec 传输后端（russh 0.65）。
//! 一次 `SshClient::exec` 走完建连 → 认证 → exec 通道 → 收全量输出 → 显式断开，
//! 无状态、不做连接池。单用户本机工具不做 known_hosts 校验，但指纹必须进 INFO 日志留痕。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::client::{self, Config, Handle, Handler};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use tokio::time::timeout as tokio_timeout;
use tracing::{info, warn};
use zeroize::Zeroizing;

pub const DEFAULT_SSH_PORT: u16 = 22; // 默认 SSH 端口
pub const SSH_CONNECT_FAILED: &str = "SSH_CONNECT_FAILED"; // 建连失败（TCP/握手/主机密钥阶段）
pub const SSH_AUTH_FAILED: &str = "SSH_AUTH_FAILED"; // 认证被拒或认证流程出错
pub const SSH_CHANNEL_FAILED: &str = "SSH_CHANNEL_FAILED"; // 开通道或发 exec 请求失败
pub const SSH_TIMEOUT: &str = "SSH_TIMEOUT"; // 建连、认证或命令执行超时
pub const SSH_KEY_LOAD_FAILED: &str = "SSH_KEY_LOAD_FAILED"; // 私钥读取、格式错误或口令错误
pub const SSH_OUTPUT_INVALID: &str = "SSH_OUTPUT_INVALID"; // 对端返回无法归属到 stdout/stderr 的扩展数据

/// 命令正文进日志的最大字符数（Unicode 字符，不是字节）。
const LOGGED_COMMAND_MAX_CHARS: usize = 512;
/// 截断标记。
const TRUNCATION_MARKER: &str = "…";
/// 单路输出（stdout / stderr 各自独立计）保留上限：4 MiB。
///
/// 命令输出不设上限时，一条 `yes` 或 `cat 大文件` 会把内存和前端/ToolResult
/// 一起打爆；4 MiB 已经远超模型单次结果预算，超出部分丢弃并在结果里标
/// `truncated`，需要全量就让调用方改用分页/落盘方式。
const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// RFC 4254 §5.2：扩展数据 ext=1 是 stderr。
const SSH_EXTENDED_DATA_STDERR: u32 = 1;
/// 指纹前缀，与 ssh-key 的 Display 输出一致。
const FINGERPRINT_LOG_PREFIX: &str = "SHA256:";
/// 对端没发 ExitStatus 时日志写 none，避免和退出码 0 混淆。
const EXIT_STATUS_MISSING: &str = "none";
const DISCONNECT_DESCRIPTION: &str = "smartlink ssh exec finished"; // 主动断开时给对端的描述，协议要求非空
const DISCONNECT_LANGUAGE_TAG: &str = "en"; // 断开消息的语言标签，协议要求非空

/// SSH 认证方式。变体可能携带凭据，故意不 derive Debug/Clone：
/// Debug 手写为 `***`，防止密码或口令随日志外泄。
pub enum SshAuth {
    /// 密码认证；值放在 `Zeroizing` 里，drop 时清零。
    Password(Zeroizing<String>),
    /// 私钥文件认证。
    KeyFile {
        /// 私钥文件路径（OpenSSH / PEM）。
        path: PathBuf,
        /// 私钥口令；未加密私钥传 `None`。
        passphrase: Option<Zeroizing<String>>,
    },
}

impl SshAuth {
    /// 只用于日志的认证方式短名，不触碰凭据内容。
    fn kind(&self) -> &'static str {
        match self {
            SshAuth::Password(_) => "password",
            SshAuth::KeyFile { .. } => "keyfile",
        }
    }
}

impl fmt::Debug for SshAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SshAuth::Password(_) => formatter.write_str("Password(***)"),
            SshAuth::KeyFile { path, passphrase } => formatter
                .debug_struct("KeyFile")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "***"))
                .finish(),
        }
    }
}

/// 一条远端命令的执行结果。
#[derive(Debug)]
pub struct SshExecOutput {
    pub exit_status: Option<u32>, // 远端退出码；对端没发 ExitStatus 时为 None，与 Some(0) 严格区分
    pub stdout: String,           // 标准输出，已按 UTF-8 有损解码；最多 MAX_EXEC_OUTPUT_BYTES 字节
    pub stderr: String,           // 标准错误，已按 UTF-8 有损解码；最多 MAX_EXEC_OUTPUT_BYTES 字节
    pub duration_ms: u64,         // 从建连到收尾的墙钟耗时，单位毫秒
    pub truncated: bool,          // 任一路输出超过保留上限、被丢弃了尾部
    pub stdout_bytes: usize,      // 标准输出实际到达的总字节数（截断前）
    pub stderr_bytes: usize,      // 标准错误实际到达的总字节数（截断前）
}

/// SSH 传输层错误：稳定错误码 + 中文原因。
#[derive(Debug)]
pub struct SshError {
    code: &'static str, // 稳定错误码，上层按它分支
    message: String,    // 给日志和界面看的中文原因
}

impl SshError {
    /// 唯一构造入口；错误码只允许用本文件定义的六个常量。
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    /// 稳定错误码，用于上层匹配。
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for SshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SshError {}

/// russh 客户端事件处理器：接受任意主机公钥（单用户本机工具的明确决策），
/// 但每次握手必须把 SHA256 指纹打进 INFO 日志，用留痕替代交互确认。
struct AcceptAnyServerKey;

impl Handler for AcceptAnyServerKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_key.public_key().fingerprint(HashAlg::Sha256).to_string();
        // Display 自带 SHA256: 前缀；自检一次，上游改格式时日志语义不会静默漂移。
        debug_assert!(fingerprint.starts_with(FINGERPRINT_LOG_PREFIX));
        info!(
            target: crate::remote::REMOTE_LOG_TARGET,
            fingerprint = %fingerprint,
            "SSH 服务器主机指纹（不做 known_hosts 校验，仅留痕）"
        );
        Ok(true)
    }
}

/// SSH exec 客户端；无状态，连接即用即关。
pub struct SshClient;

impl SshClient {
    /// 建连 → 认证 → 开 exec 通道 → 收全量输出 → 关闭。
    pub async fn exec(
        host: &str,
        port: u16,
        username: &str,
        auth: &SshAuth,
        command: &str,
        timeout: Duration,
    ) -> Result<SshExecOutput, SshError> {
        let started = Instant::now();
        let logged_command = truncate_command_for_log(command);
        info!(
            target: crate::remote::REMOTE_LOG_TARGET,
            host, port, username, auth = auth.kind(), command = %logged_command,
            "SSH exec 开始"
        );

        // 阶段一：建连 + 认证，用完整超时预算。
        let session = match tokio_timeout(
            timeout,
            Self::connect_and_authenticate(host, port, username, auth),
        )
        .await
        {
            Ok(Ok(session)) => session,
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, host, port, "SSH 建连或认证超时");
                // 被取消的 future 会把已建好的 Handle 一起 drop，TCP 随之关闭。
                return Err(SshError::new(SSH_TIMEOUT, "建连或认证超时"));
            }
        };

        // 阶段二：跑命令，只花剩下的预算；预算耗尽立刻超时。
        let remaining = timeout.saturating_sub(started.elapsed());
        let collected = match tokio_timeout(remaining, Self::collect_exec(&session, command)).await
        {
            Ok(result) => result,
            Err(_) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, "SSH 命令执行超时");
                Err(SshError::new(SSH_TIMEOUT, "命令执行超时"))
            }
        };

        // 超时分支也必须显式 disconnect：Handle 的 Drop 只关本地 TCP，
        // 不给对端发 SSH_MSG_DISCONNECT，对端可能挂着半开会话。
        if let Err(error) = session
            .disconnect(Disconnect::ByApplication, DISCONNECT_DESCRIPTION, DISCONNECT_LANGUAGE_TAG)
            .await
        {
            warn!(target: crate::remote::REMOTE_LOG_TARGET, error = %error, "SSH 主动断开失败，忽略");
        }

        let collected = collected?;
        let duration_ms = elapsed_millis(started.elapsed());
        info!(
            target: crate::remote::REMOTE_LOG_TARGET,
            exit_status = %describe_exit_status(collected.exit_status),
            succeeded = exit_status_succeeded(collected.exit_status),
            stdout_bytes = collected.stdout_bytes,
            stderr_bytes = collected.stderr_bytes,
            truncated = collected.truncated,
            duration_ms,
            "SSH exec 完成"
        );
        Ok(SshExecOutput {
            exit_status: collected.exit_status,
            stdout: String::from_utf8_lossy(&collected.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&collected.stderr).into_owned(),
            duration_ms,
            truncated: collected.truncated,
            stdout_bytes: collected.stdout_bytes,
            stderr_bytes: collected.stderr_bytes,
        })
    }

    /// 建连并完成认证；错误按阶段映射到稳定错误码。
    async fn connect_and_authenticate(
        host: &str,
        port: u16,
        username: &str,
        auth: &SshAuth,
    ) -> Result<Handle<AcceptAnyServerKey>, SshError> {
        let config = Arc::new(Config::default());
        let mut session =
            client::connect(config, (host, port), AcceptAnyServerKey).await.map_err(|error| {
                SshError::new(SSH_CONNECT_FAILED, format!("连接 {host}:{port} 失败: {error}"))
            })?;

        let auth_result = match auth {
            SshAuth::Password(password) => {
                session.authenticate_password(username, password.as_str()).await.map_err(
                    |error| SshError::new(SSH_AUTH_FAILED, format!("密码认证请求失败: {error}")),
                )?
            }
            SshAuth::KeyFile { path, passphrase } => {
                let private_key = Self::load_private_key(path, passphrase.as_ref()).await?;
                // 未启用 rsa 特性（见 core/Cargo.toml），统一传 None；非 RSA 算法会忽略它。
                let with_hash_alg = PrivateKeyWithHashAlg::new(Arc::new(private_key), None);
                session.authenticate_publickey(username, with_hash_alg).await.map_err(|error| {
                    SshError::new(SSH_AUTH_FAILED, format!("公钥认证请求失败: {error}"))
                })?
            }
        };

        if !auth_result.success() {
            return Err(SshError::new(
                SSH_AUTH_FAILED,
                format!("用户 {username} 认证被服务器拒绝"),
            ));
        }
        info!(target: crate::remote::REMOTE_LOG_TARGET, username, auth = auth.kind(), "SSH 认证成功");
        Ok(session)
    }

    /// 载入私钥。`load_secret_key` 内部用 std::fs 阻塞读盘，所以丢进阻塞线程池。
    async fn load_private_key(
        path: &Path,
        passphrase: Option<&Zeroizing<String>>,
    ) -> Result<keys::PrivateKey, SshError> {
        let path = path.to_path_buf();
        // 口令复制一份进闭包并用 Zeroizing 包住，任务结束即清零。
        let passphrase = passphrase.map(|value| Zeroizing::new(value.as_str().to_owned()));
        tokio::task::spawn_blocking(move || {
            keys::load_secret_key(&path, passphrase.as_deref().map(String::as_str))
        })
        .await
        .map_err(|error| SshError::new(SSH_KEY_LOAD_FAILED, format!("私钥载入任务失败: {error}")))?
        .map_err(|error| SshError::new(SSH_KEY_LOAD_FAILED, format!("私钥载入失败: {error}")))
    }

    /// 开 exec 通道，在保留上限内收 stdout / stderr / 退出码。
    ///
    /// 超过上限后不再追加，但继续等通道关闭，好拿到 ExitStatus；
    /// 直接 break 会让退出码丢失，调用方分不清「跑完了」和「被砍了」。
    async fn collect_exec(
        session: &Handle<AcceptAnyServerKey>,
        command: &str,
    ) -> Result<CollectedExec, SshError> {
        let mut channel = session.channel_open_session().await.map_err(|error| {
            SshError::new(SSH_CHANNEL_FAILED, format!("打开 exec 通道失败: {error}"))
        })?;
        channel.exec(true, command.to_owned().into_bytes()).await.map_err(|error| {
            SshError::new(SSH_CHANNEL_FAILED, format!("发送 exec 请求失败: {error}"))
        })?;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut stdout_bytes = 0usize;
        let mut stderr_bytes = 0usize;
        let mut truncated = false;
        let mut exit_status = None;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    stdout_bytes = stdout_bytes.saturating_add(data.len());
                    append_capped(&mut stdout, &data, &mut truncated);
                }
                ChannelMsg::ExtendedData { data, ext } if ext == SSH_EXTENDED_DATA_STDERR => {
                    stderr_bytes = stderr_bytes.saturating_add(data.len());
                    append_capped(&mut stderr, &data, &mut truncated);
                }
                ChannelMsg::ExtendedData { ext, .. } => {
                    return Err(SshError::new(
                        SSH_OUTPUT_INVALID,
                        format!("收到未知扩展数据类型 ext={ext}"),
                    ));
                }
                ChannelMsg::ExitStatus { exit_status: code } => exit_status = Some(code),
                ChannelMsg::Close => break,
                // Eof / Open 等对 exec 结果没影响，wait() 自己会收敛到 None。
                _ => {}
            }
        }
        Ok(CollectedExec { exit_status, stdout, stderr, truncated, stdout_bytes, stderr_bytes })
    }
}

/// `collect_exec` 的原始产物：字节缓冲还没做 UTF-8 解码。
struct CollectedExec {
    exit_status: Option<u32>, // 远端退出码
    stdout: Vec<u8>,          // 已按上限截断的 stdout 原始字节
    stderr: Vec<u8>,          // 已按上限截断的 stderr 原始字节
    truncated: bool,          // 是否发生过截断
    stdout_bytes: usize,      // stdout 到达总字节数（截断前）
    stderr_bytes: usize,      // stderr 到达总字节数（截断前）
}

/// 把一段输出追加进缓冲；累计到 `MAX_EXEC_OUTPUT_BYTES` 后只丢不写。
fn append_capped(buffer: &mut Vec<u8>, data: &[u8], truncated: &mut bool) {
    if buffer.len() >= MAX_EXEC_OUTPUT_BYTES {
        *truncated = true;
        return;
    }
    let remaining = MAX_EXEC_OUTPUT_BYTES - buffer.len();
    if data.len() <= remaining {
        buffer.extend_from_slice(data);
    } else {
        buffer.extend_from_slice(&data[..remaining]);
        *truncated = true;
    }
}

/// 按 Unicode 字符截断命令正文，防止长命令刷爆日志，也避免切出半个 UTF-8。
fn truncate_command_for_log(command: &str) -> String {
    let mut chars = command.chars();
    let mut head: String = chars.by_ref().take(LOGGED_COMMAND_MAX_CHARS).collect();
    if chars.next().is_some() {
        head.push_str(TRUNCATION_MARKER);
    }
    head
}

/// 只有对端明确回报 0 才算成功；没发 ExitStatus 一律视为未知失败。
fn exit_status_succeeded(exit_status: Option<u32>) -> bool {
    matches!(exit_status, Some(0))
}

/// Option<u32> → 日志字段：None 显式写 none，不和 0 混。
fn describe_exit_status(exit_status: Option<u32>) -> String {
    exit_status.map_or_else(|| EXIT_STATUS_MISSING.to_owned(), |code| code.to_string())
}

/// Duration → 毫秒；极端长跑超出 u64 时饱和，不 panic。
fn elapsed_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn auth_debug_never_leaks_secrets() {
        let rendered = format!("{:?}", SshAuth::Password(Zeroizing::new("hunter2".to_owned())));
        assert!(rendered.contains("***"));
        assert!(!rendered.contains("hunter2"));

        let key_file = SshAuth::KeyFile {
            path: PathBuf::from("C:/keys/id_ed25519"),
            passphrase: Some(Zeroizing::new("topsecret".to_owned())),
        };
        let rendered = format!("{key_file:?}");
        assert!(rendered.contains("***"));
        assert!(!rendered.contains("topsecret"));
        // 路径本身不是秘密，保留下来方便排障。
        assert!(rendered.contains("id_ed25519"));
    }

    #[test]
    fn command_log_truncates_by_chars() {
        assert_eq!(truncate_command_for_log("echo hi"), "echo hi");
        // ASCII 与中文都按字符截断，中文结果仍是合法 UTF-8，不能切出半个汉字。
        for long in [
            "a".repeat(LOGGED_COMMAND_MAX_CHARS + 100),
            "中".repeat(LOGGED_COMMAND_MAX_CHARS + 100),
        ] {
            let truncated = truncate_command_for_log(&long);
            assert_eq!(truncated.chars().count(), LOGGED_COMMAND_MAX_CHARS + 1);
            assert!(truncated.ends_with(TRUNCATION_MARKER));
            assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
        }
    }

    #[test]
    fn missing_exit_status_differs_from_zero() {
        assert!(!exit_status_succeeded(None));
        assert_eq!(describe_exit_status(None), EXIT_STATUS_MISSING);
        assert!(exit_status_succeeded(Some(0)));
        assert_eq!(describe_exit_status(Some(0)), "0");
        assert!(!exit_status_succeeded(Some(1)));
    }

    /// 超限输出必须只丢尾部、不越界，并且给上层留一个 truncated 标记。
    /// 这条测试守住「一条 yes 把内存打爆」的回归。
    #[test]
    fn append_capped_stops_at_limit_and_flags_truncation() {
        let chunk = vec![b'a'; 1024 * 1024];
        let mut buffer = Vec::new();
        let mut truncated = false;
        for _ in 0..(MAX_EXEC_OUTPUT_BYTES / chunk.len()) {
            append_capped(&mut buffer, &chunk, &mut truncated);
        }
        assert_eq!(buffer.len(), MAX_EXEC_OUTPUT_BYTES);
        assert!(!truncated);
        append_capped(&mut buffer, b"x", &mut truncated);
        assert_eq!(buffer.len(), MAX_EXEC_OUTPUT_BYTES);
        assert!(truncated);
    }

    #[test]
    fn error_display_has_code_and_reason() {
        let error = SshError::new(SSH_TIMEOUT, "连接超时");
        assert_eq!(error.code(), SSH_TIMEOUT);
        assert_eq!(error.to_string(), "SSH_TIMEOUT: 连接超时");
        assert_eq!(FINGERPRINT_LOG_PREFIX, "SHA256:");
    }
}
