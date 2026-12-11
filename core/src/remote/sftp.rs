//! SSH SFTP 协议层：按 `RemoteSessionId` 挂一条 SFTP v3 会话，提供目录列表与分块读写；不碰 AI 工具面 / UI。

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::session::RemoteSessionId;
use super::ssh::SshAuth;
use russh::Disconnect;
use russh::client::{self, Config as SshConfig, Handle, Handler};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::error::Error as SftpLibError;
use russh_sftp::client::{Config as SftpConfig, SftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::time::timeout as tokio_timeout;
use tracing::{debug, info, warn};

/// 单次分块读/写上限 256 KiB：与 SFTP 默认报文上限一致，再大对端会拒包。
pub const SFTP_CHUNK_MAX_BYTES: u32 = 256 * 1024;
/// 远端路径最大字符数（Unicode 字符，非字节），防止异常路径刷爆日志与内存。
pub const SFTP_PATH_MAX_CHARS: usize = 4096;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10); // TCP + SSH 握手预算
const AUTH_TIMEOUT: Duration = Duration::from_secs(10); // 单次认证预算
const OPEN_TIMEOUT: Duration = Duration::from_secs(10); // 开通道 / subsystem / SFTP 握手预算
const IO_TIMEOUT: Duration = Duration::from_secs(30); // 单次目录或文件操作预算
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5); // 关闭收尾预算
const MILLIS_PER_SECOND: i64 = 1000; // SFTP mtime 单位是秒，这里换毫秒
const DISCONNECT_DESCRIPTION: &str = "smartlink sftp closed"; // 协议要求非空断开描述
const DISCONNECT_LANGUAGE_TAG: &str = "en"; // 协议要求非空语言标签
const FINGERPRINT_MISSING: &str = "unknown"; // 拿不到指纹时的日志占位，避免与真实指纹混淆
/// 递归删除非空目录时的最大深度，防止异常嵌套目录栈溢出。
const MAX_REMOVE_DEPTH: usize = 32;
/// 单次递归删除最多删除的条目数，防止误删整棵系统目录树。
const MAX_REMOVE_ENTRIES: usize = 4_096;

/// 一个远端目录项；字段名按前端契约用 camelCase。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SftpEntry {
    pub name: String,          // 文件名（不含父目录）
    pub path: String,          // 远端完整路径，原样回传
    pub is_dir: bool,          // 是否目录
    pub size: u64,             // 字节大小；目录通常为 0
    pub modified_unix_ms: i64, // 修改时间（Unix 毫秒），对端未提供时为 0
}

/// SFTP 层错误；全部中文 `Display`，不携带任何凭据内容。
#[derive(Debug)]
pub enum SftpError {
    Connect(String),                    // 建连、认证、开通道或 SFTP 握手失败
    Io(String),                         // 本地 I/O 或超时
    Protocol(String),                   // 对端返回协议错误或无法归类
    NotFound(String),                   // 远端路径不存在
    TooLarge { size: u64, limit: u64 }, // 数据超上限：实际字节数 / 允许字节数
    Unsupported(String),                // 对端声明不支持该操作
    NotOpen(RemoteSessionId),           // 该会话尚未 open（或已 close）
    BadPath(String),                    // 路径为空、含 NUL 或超长
}

impl fmt::Display for SftpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(v) => write!(f, "SFTP 连接失败：{v}"),
            Self::Io(v) => write!(f, "SFTP 读写失败：{v}"),
            Self::Protocol(v) => write!(f, "SFTP 协议错误：{v}"),
            Self::NotFound(v) => write!(f, "SFTP 路径不存在：{v}"),
            Self::TooLarge { size, limit } => {
                write!(f, "SFTP 数据超限：{size} 字节，上限 {limit} 字节")
            }
            Self::Unsupported(v) => write!(f, "SFTP 不支持的操作：{v}"),
            Self::NotOpen(id) => write!(f, "SFTP 会话 {} 尚未建立", id.get()),
            Self::BadPath(v) => write!(f, "SFTP 路径非法：{v}"),
        }
    }
}

impl std::error::Error for SftpError {}

/// 主机密钥处理器：接受任意公钥（单用户本机工具的既定决策），但指纹必须进 INFO 留痕。
struct FingerprintHandler {
    seen: Arc<Mutex<Option<String>>>,
}

impl Handler for FingerprintHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        *lock(&self.seen) = Some(fingerprint.clone());
        info!(target: crate::remote::REMOTE_LOG_TARGET, fingerprint = %fingerprint, "SFTP 建连：SSH 主机指纹（不做 known_hosts 校验，仅留痕）");
        Ok(true)
    }
}

/// 一条已建立的连接：`handle` 只用于显式断开，`session` 承载文件操作。
struct SftpConn {
    handle: Handle<FingerprintHandler>,
    session: SftpSession,
}

/// 待建连参数；`open` 时从 pending 取出并消费。
struct ConnSpec {
    host: String,     // 远端主机名或 IP
    port: u16,        // 远端 SFTP 端口，通常 22
    username: String, // 远端账号
    auth: SshAuth,    // 认证方式；凭据在 SshAuth 内已是 Zeroizing
}

/// SFTP 会话管理器；挂在 Core 上时字段名为 `remote_sftp`。
pub struct SftpManager {
    /// 已建连的会话。
    conns: Mutex<HashMap<u64, Arc<SftpConn>>>,
    /// 已登记、尚未完成 `open` 的建连参数（用 `Arc` 避免克隆明文凭据；`open` 成功后立即移除，
    /// `close` 时无条件清除防内存泄漏，T2）。
    pending: Mutex<HashMap<u64, Arc<ConnSpec>>>,
    /// 按 session_id 串行化 `open`：并发调用不互相抢空 `pending` 报假 `NotOpen`（T2）。
    open_locks: Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
}

impl SftpManager {
    pub fn new() -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            open_locks: Mutex::new(HashMap::new()),
        }
    }

    /// 取得某个 session 专属的建连串行锁。
    fn open_lock(&self, session_id: u64) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.open_locks);
        Arc::clone(locks.entry(session_id).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))))
    }

    /// 为既有 SSH 会话登记建连参数；`ssh_pty` 不暴露 handle，故必须先登记再 `open`。
    pub fn register_connection(
        &self,
        session: RemoteSessionId,
        host: String,
        port: u16,
        username: String,
        auth: SshAuth,
    ) {
        info!(target: crate::remote::REMOTE_LOG_TARGET, session = session.get(), host = %host, port, username = %username, auth = auth_kind(&auth), "SFTP 已登记连接参数");
        lock(&self.pending)
            .insert(session.get(), Arc::new(ConnSpec { host, port, username, auth }));
    }

    /// 建立 SFTP 会话；同一 session 重复或并发调用幂等串行返回，建连失败保留参数供重试（T2）。
    pub async fn open(&self, session: RemoteSessionId) -> Result<(), SftpError> {
        if lock(&self.conns).contains_key(&session.get()) {
            return Ok(());
        }
        let gate = self.open_lock(session.get());
        let _guard = gate.lock().await;
        if lock(&self.conns).contains_key(&session.get()) {
            return Ok(());
        }
        // 只借用 Arc 建连，失败时不移除 pending，避免一次网络抖动后永久 NotOpen（T2）。
        let spec =
            lock(&self.pending).get(&session.get()).cloned().ok_or(SftpError::NotOpen(session))?;
        let (conn, fingerprint) = Self::dial(&spec).await?;
        if lock(&self.conns).insert(session.get(), Arc::new(conn)).is_some() {
            warn!(target: crate::remote::REMOTE_LOG_TARGET, session = session.get(), "SFTP 该会话已有连接，旧连接被丢弃");
        }
        // 建连成功后再消费 pending，令其中 Zeroizing 凭据随 Arc 释放立即清零。
        lock(&self.pending).remove(&session.get());
        info!(target: crate::remote::REMOTE_LOG_TARGET, session = session.get(), host = %spec.host, port = spec.port, username = %spec.username, auth = auth_kind(&spec.auth), fingerprint = %fingerprint.as_deref().unwrap_or(FINGERPRINT_MISSING), "SFTP 会话已建立");
        Ok(())
    }

    /// 查询远端 SFTP 当前工作目录（通常为登录用户主目录，如 `/home/kali` 或 `/root`）；
    /// 对端不支持或返回空串时回落 `"/"`。
    pub async fn pwd(&self, session: RemoteSessionId) -> Result<String, SftpError> {
        let conn = self.conn(session)?;
        match with_lib(conn.session.canonicalize("."), "获取当前目录").await {
            Ok(path) if !path.trim().is_empty() => Ok(path),
            Ok(_) => Ok("/".to_owned()),
            Err(error) => {
                debug!(
                    target: crate::remote::REMOTE_LOG_TARGET,
                    session = session.get(),
                    %error,
                    "SFTP canonicalize(\".\") 失败，回落根目录 /"
                );
                Ok("/".to_owned())
            }
        }
    }

    /// 列目录；`ReadDir` 迭代自动跳过 `.` 与 `..`，并对符号链接探测真实目标类型，
    /// 避免 Linux `/bin`、`/lib` 等目录软链接被误判为普通文件而无法进入。
    pub async fn list(
        &self,
        session: RemoteSessionId,
        path: &str,
    ) -> Result<Vec<SftpEntry>, SftpError> {
        validate_path(path)?;
        let conn = self.conn(session)?;
        let entries = with_lib(conn.session.read_dir(path), "列出目录").await?;
        let mut result = Vec::new();
        for entry in entries {
            let mut metadata = entry.metadata();
            let entry_path = entry.path();
            let mut is_dir = entry.file_type().is_dir() || metadata.is_dir();
            if !is_dir
                && entry.file_type().is_symlink()
                && let Ok(target_meta) =
                    with_lib(conn.session.metadata(&entry_path), "探测链接目标").await
            {
                is_dir = target_meta.is_dir();
                metadata = target_meta;
            }
            result.push(entry_from_attrs(entry.file_name(), entry_path, &metadata, is_dir));
        }
        Ok(result)
    }

    /// 从 `offset` 起读至多 `len` 字节；`offset` 越界返回空。
    pub async fn read_chunk(
        &self,
        session: RemoteSessionId,
        path: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, SftpError> {
        Ok(self.read_chunk_meta(session, path, offset, len).await?.0)
    }

    /// 同 [`SftpManager::read_chunk`]，额外回传文件总大小（字节）。
    ///
    /// 为什么需要总大小：调用方要判断「还有没有后续」。只比较本次读到的长度
    /// 无法区分「正好读到文件尾」和「读满上限还有剩余」，只能保守地猜一边。
    pub async fn read_chunk_meta(
        &self,
        session: RemoteSessionId,
        path: &str,
        offset: u64,
        len: u32,
    ) -> Result<(Vec<u8>, u64), SftpError> {
        validate_path(path)?;
        check_read_len(len)?;
        let conn = self.conn(session)?;
        let total = with_lib(conn.session.metadata(path), "读取文件属性").await?.len();
        if offset >= total {
            return Ok((Vec::new(), total));
        }
        let want = usize::try_from((total - offset).min(u64::from(len))).unwrap_or(0);
        let mut file = with_lib(conn.session.open(path), "打开文件").await?;
        with_io(file.seek(std::io::SeekFrom::Start(offset)), "定位读取位置").await?;
        let mut buffer = vec![0_u8; want];
        let mut filled = 0_usize;
        while filled < want {
            let read = with_io(file.read(&mut buffer[filled..]), "读取文件").await?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        with_io(file.close(), "关闭文件").await?;
        buffer.truncate(filled);
        Ok((buffer, total))
    }

    /// 从 `offset` 起写入 `data`；`offset == 0 && truncate` 表示整文件覆盖。
    pub async fn write_chunk(
        &self,
        session: RemoteSessionId,
        path: &str,
        offset: u64,
        data: &[u8],
        truncate: bool,
    ) -> Result<(), SftpError> {
        validate_path(path)?;
        if data.len() > usize::try_from(SFTP_CHUNK_MAX_BYTES).unwrap_or(usize::MAX) {
            return Err(SftpError::TooLarge {
                size: data.len() as u64,
                limit: u64::from(SFTP_CHUNK_MAX_BYTES),
            });
        }
        let conn = self.conn(session)?;
        let mut file = if truncate && offset == 0 {
            with_lib(conn.session.create(path), "创建文件").await?
        } else {
            match with_lib(
                conn.session.open_with_flags(path, OpenFlags::READ | OpenFlags::WRITE),
                "打开文件",
            )
            .await
            {
                Ok(file) => file,
                Err(SftpError::NotFound(_)) => {
                    with_lib(conn.session.create(path), "创建文件").await?
                }
                Err(other) => return Err(other),
            }
        };
        with_io(file.seek(std::io::SeekFrom::Start(offset)), "定位写入位置").await?;
        with_io(file.write_all(data), "写入文件").await?;
        // P2-6：部分 OpenSSH / Windows SFTP 服务端不实现 fsync@openssh.com 扩展，
        // 返回 OpUnsupported 时视为兼容忽略，仅对真实 I/O 或协议错误报错。
        ignore_sync_unsupported(with_lib(file.sync_all(), "刷新文件").await, session, path)?;
        with_io(file.close(), "关闭文件").await?;
        Ok(())
    }

    pub async fn mkdir(&self, session: RemoteSessionId, path: &str) -> Result<(), SftpError> {
        validate_path(path)?;
        with_lib(self.conn(session)?.session.create_dir(path), "创建目录").await
    }

    /// 删除文件或目录；目录非空时按后序递归清理子项（绝不穿透符号链接目录，且禁止删除根目录 `/`）。
    pub async fn remove(
        &self,
        session: RemoteSessionId,
        path: &str,
        is_dir: bool,
    ) -> Result<(), SftpError> {
        validate_path(path)?;
        let conn = self.conn(session)?;
        if !is_dir {
            return with_lib(conn.session.remove_file(path), "删除文件").await;
        }
        if is_root_path(path) {
            return Err(SftpError::BadPath("禁止删除根目录".to_owned()));
        }
        // 先尝试直接删除空目录；空目录只需一次往返，非空时再递归清理子项。
        if with_lib(conn.session.remove_dir(path), "删除目录").await.is_ok() {
            return Ok(());
        }
        remove_dir_recursive(&conn.session, path).await
    }

    /// 重命名；是否允许覆盖由服务端语义决定。
    pub async fn rename(
        &self,
        session: RemoteSessionId,
        from: &str,
        to: &str,
    ) -> Result<(), SftpError> {
        validate_path(from)?;
        validate_path(to)?;
        with_lib(self.conn(session)?.session.rename(from, to), "重命名").await
    }

    /// 关闭 SFTP 会话；同时清理未消费的 `pending` 凭据与串行锁，未打开时幂等返回成功（T2）。
    pub async fn close(&self, session: RemoteSessionId) -> Result<(), SftpError> {
        let key = session.get();
        // 无论是否曾 open 过，关闭会话时必须立即清掉 pending 中的明文凭据。
        lock(&self.pending).remove(&key);
        lock(&self.open_locks).remove(&key);
        let Some(conn) = lock(&self.conns).remove(&key) else {
            return Ok(());
        };
        Self::shutdown(session, &conn).await;
        Ok(())
    }

    /// 先关 SFTP 再断 SSH；两步都只记日志，失败不阻塞幂等关闭。
    async fn shutdown(session: RemoteSessionId, conn: &SftpConn) {
        let tag = session.get();
        match tokio_timeout(SHUTDOWN_TIMEOUT, conn.session.close()).await {
            Ok(Ok(())) => {
                info!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, "SFTP 会话已关闭")
            }
            Ok(Err(error)) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, error = %error, "SFTP close 失败，忽略")
            }
            Err(_) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, "SFTP close 超时，忽略")
            }
        }
        let disconnect = conn.handle.disconnect(
            Disconnect::ByApplication,
            DISCONNECT_DESCRIPTION,
            DISCONNECT_LANGUAGE_TAG,
        );
        match tokio_timeout(SHUTDOWN_TIMEOUT, disconnect).await {
            Ok(Ok(())) => {
                info!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, "SFTP SSH 连接已断开")
            }
            Ok(Err(error)) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, error = %error, "SFTP 断开失败，忽略")
            }
            Err(_) => {
                warn!(target: crate::remote::REMOTE_LOG_TARGET, session = tag, "SFTP 断开超时，忽略")
            }
        }
    }

    /// 建连 → 认证 → 开通道 → 申请 sftp subsystem → SFTP 握手。
    async fn dial(spec: &ConnSpec) -> Result<(SftpConn, Option<String>), SftpError> {
        let seen = Arc::new(Mutex::new(None));
        let handler = FingerprintHandler { seen: Arc::clone(&seen) };
        let target = (spec.host.as_str(), spec.port);
        let mut handle = tokio_timeout(
            CONNECT_TIMEOUT,
            client::connect(Arc::new(SshConfig::default()), target, handler),
        )
        .await
        .map_err(|_| SftpError::Connect(format!("连接 {}:{} 超时", spec.host, spec.port)))?
        .map_err(|error| {
            SftpError::Connect(format!("连接 {}:{} 失败: {error}", spec.host, spec.port))
        })?;
        tokio_timeout(AUTH_TIMEOUT, authenticate(&mut handle, spec))
            .await
            .map_err(|_| SftpError::Connect("认证超时".to_owned()))??;
        let channel = tokio_timeout(OPEN_TIMEOUT, handle.channel_open_session())
            .await
            .map_err(|_| SftpError::Connect("打开会话通道超时".to_owned()))?
            .map_err(|error| SftpError::Connect(format!("打开会话通道失败: {error}")))?;
        // want_reply 必须 false：russh 的 ChannelStream 读半会把 Success 包当成数据自旋。
        tokio_timeout(OPEN_TIMEOUT, channel.request_subsystem(false, "sftp"))
            .await
            .map_err(|_| SftpError::Connect("申请 sftp 子系统超时".to_owned()))?
            .map_err(|error| SftpError::Connect(format!("申请 sftp 子系统失败: {error}")))?;
        let session = tokio_timeout(
            OPEN_TIMEOUT,
            SftpSession::new_with_config(channel.into_stream(), SftpConfig::default()),
        )
        .await
        .map_err(|_| SftpError::Connect("SFTP 握手超时".to_owned()))?
        .map_err(|error| SftpError::Protocol(format!("SFTP 握手失败: {error}")))?;
        Ok((SftpConn { handle, session }, lock(&seen).clone()))
    }

    /// 取已建连接；未 open 返回 `NotOpen`。
    fn conn(&self, session: RemoteSessionId) -> Result<Arc<SftpConn>, SftpError> {
        lock(&self.conns).get(&session.get()).cloned().ok_or(SftpError::NotOpen(session))
    }
}

impl Default for SftpManager {
    fn default() -> Self {
        Self::new()
    }
}

/// 认证：密码与私钥两条路，与 `ssh.rs` 保持同一范式。
async fn authenticate(
    handle: &mut Handle<FingerprintHandler>,
    spec: &ConnSpec,
) -> Result<(), SftpError> {
    let outcome = match &spec.auth {
        SshAuth::Password(password) => handle
            .authenticate_password(spec.username.as_str(), password.as_str())
            .await
            .map_err(|error| SftpError::Connect(format!("密码认证请求失败: {error}")))?,
        SshAuth::KeyFile { path, passphrase } => {
            let path = path.clone();
            let passphrase = passphrase.as_ref().map(|value| value.as_str().to_owned());
            let loaded = tokio::task::spawn_blocking(move || {
                keys::load_secret_key(&path, passphrase.as_deref())
            })
            .await
            .map_err(|error| SftpError::Connect(format!("私钥载入任务失败: {error}")))?
            .map_err(|error| SftpError::Connect(format!("私钥载入失败: {error}")))?;
            // 未启用 rsa 特性（见 core/Cargo.toml），统一传 None；非 RSA 算法会忽略它。
            handle
                .authenticate_publickey(
                    spec.username.as_str(),
                    PrivateKeyWithHashAlg::new(Arc::new(loaded), None),
                )
                .await
                .map_err(|error| SftpError::Connect(format!("公钥认证请求失败: {error}")))?
        }
    };
    if !outcome.success() {
        return Err(SftpError::Connect(format!("用户 {} 认证被服务器拒绝", spec.username)));
    }
    Ok(())
}

/// 目录项组装；纯函数，离线单测无需网络。
pub(crate) fn entry_from_attrs(
    name: String,
    path: String,
    attributes: &FileAttributes,
    is_dir: bool,
) -> SftpEntry {
    let modified_unix_ms =
        attributes.mtime.map_or(0, |seconds| i64::from(seconds) * MILLIS_PER_SECOND);
    SftpEntry { name, path, is_dir, size: attributes.len(), modified_unix_ms }
}

/// 校验读长度：0 与超上限都拒绝，避免空读或超报文。
pub(crate) fn check_read_len(len: u32) -> Result<(), SftpError> {
    if len == 0 || len > SFTP_CHUNK_MAX_BYTES {
        return Err(SftpError::TooLarge {
            size: u64::from(len),
            limit: u64::from(SFTP_CHUNK_MAX_BYTES),
        });
    }
    Ok(())
}

/// 校验远端路径：非空、无 NUL、按字符计不超上限。
pub(crate) fn validate_path(path: &str) -> Result<(), SftpError> {
    if path.is_empty() {
        return Err(SftpError::BadPath("路径为空".to_owned()));
    }
    if path.contains('\0') {
        return Err(SftpError::BadPath("路径含 NUL 字符".to_owned()));
    }
    if path.chars().count() > SFTP_PATH_MAX_CHARS {
        return Err(SftpError::BadPath(format!("路径超过 {SFTP_PATH_MAX_CHARS} 字符")));
    }
    Ok(())
}

/// 认证方式短名，只用于日志。
pub(crate) fn auth_kind(auth: &SshAuth) -> &'static str {
    match auth {
        SshAuth::Password(_) => "password",
        SshAuth::KeyFile { .. } => "keyfile",
    }
}

/// SFTP 库错误 → 本层错误。
fn map_lib_error(error: SftpLibError, what: &str) -> SftpError {
    match error {
        SftpLibError::Status(status) if status.status_code == StatusCode::NoSuchFile => {
            SftpError::NotFound(format!("{what}: 路径不存在"))
        }
        SftpLibError::Status(status) if status.status_code == StatusCode::OpUnsupported => {
            SftpError::Unsupported(format!("{what}: 对端不支持"))
        }
        SftpLibError::Timeout => SftpError::Io(format!("{what}: 对端响应超时")),
        other => SftpError::Protocol(format!("{what}: {other}")),
    }
}

/// 给 SFTP 库 future 统一套 IO 超时与错误映射。
async fn with_lib<T, F: Future<Output = Result<T, SftpLibError>>>(
    future: F,
    what: &str,
) -> Result<T, SftpError> {
    match tokio_timeout(IO_TIMEOUT, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(map_lib_error(error, what)),
        Err(_) => Err(SftpError::Io(format!("{what}超时"))),
    }
}

/// `File` 的读写错误被库收成 `io::Error`，只能原样带出文本。
async fn with_io<T, F: Future<Output = std::io::Result<T>>>(
    future: F,
    what: &str,
) -> Result<T, SftpError> {
    match tokio_timeout(IO_TIMEOUT, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(SftpError::Io(format!("{what}: {error}"))),
        Err(_) => Err(SftpError::Io(format!("{what}超时"))),
    }
}

/// `file.sync_all()` 遇到服务端不支持 `fsync@openssh.com`（`OpUnsupported`）时降级忽略（P2-6）。
pub(crate) fn ignore_sync_unsupported(
    result: Result<(), SftpError>,
    session: RemoteSessionId,
    path: &str,
) -> Result<(), SftpError> {
    match result {
        Ok(()) => Ok(()),
        Err(SftpError::Unsupported(reason)) => {
            debug!(
                target: crate::remote::REMOTE_LOG_TARGET,
                session = session.get(),
                %path,
                %reason,
                "对端 SFTP 不支持 sync_all 扩展，已忽略"
            );
            Ok(())
        }
        Err(other) => Err(other),
    }
}

/// 判定是否为根目录（禁止递归删除）。
pub(crate) fn is_root_path(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed == "/" || trimmed.chars().all(|ch| ch == '/')
}

/// 迭代式递归删除非空目录：只根据 `read_dir` 原始 `lstat` 类型决定是否进入子目录，
/// 遇到符号链接一律按文件 `remove_file` 解链，绝不穿透链接目标造成误删或环路。
async fn remove_dir_recursive(session: &SftpSession, root: &str) -> Result<(), SftpError> {
    let mut stack: Vec<(String, usize, bool)> = vec![(root.to_owned(), 0, false)];
    let mut visited = 0usize;

    while let Some((dir, depth, expanded)) = stack.pop() {
        if expanded {
            with_lib(session.remove_dir(&dir), "删除目录").await?;
            continue;
        }
        if depth > MAX_REMOVE_DEPTH {
            return Err(SftpError::Protocol(format!(
                "目录层级超过安全上限（{MAX_REMOVE_DEPTH} 层），已中止删除"
            )));
        }
        let entries = with_lib(session.read_dir(&dir), "枚举待删目录").await?;
        stack.push((dir, depth, true));
        for entry in entries {
            visited += 1;
            if visited > MAX_REMOVE_ENTRIES {
                return Err(SftpError::TooLarge {
                    size: visited as u64,
                    limit: MAX_REMOVE_ENTRIES as u64,
                });
            }
            let child_path = entry.path();
            let ft = entry.file_type();
            if ft.is_dir() && !ft.is_symlink() {
                stack.push((child_path, depth + 1, false));
            } else {
                with_lib(session.remove_file(&child_path), "删除子文件").await?;
            }
        }
    }
    Ok(())
}

/// 锁中毒不 panic：映射表取回内部值继续用，比整条链路崩掉好。
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
