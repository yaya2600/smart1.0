//! SSH 交互式 PTY 会话（持久终端后端）。
//!
//! 与 [`super::ssh`] 的一次性 exec 不同：连接、会话通道与远端 shell 都留在内存，
//! 后台任务把 stdout/stderr 按到达顺序收进共享输出缓冲，前端按「绝对字节游标」拉增量。
//! 单用户本机工具不做 known_hosts 校验，但握手指纹必须进 INFO 日志留痕。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use russh::client::{self, Config, Handle, Handler};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, Disconnect};
use tokio::time::timeout as tokio_timeout;
use tracing::{info, warn};

use super::REMOTE_LOG_TARGET;
use super::ssh::{SSH_AUTH_FAILED, SSH_CHANNEL_FAILED, SSH_CONNECT_FAILED, SSH_TIMEOUT, SshError};

const OUTPUT_RETAIN_BYTES: usize = 1 << 20; // 远端输出保留窗口 1 MiB：终端回看够用，再大只会推高 IPC 拷贝成本
const READ_CHUNK_MAX_BYTES: usize = 64 * 1024; // 单次 read 上限 64 KiB：一次 IPC 抢太多字节会把 UI 拖死
const WRITE_TIMEOUT: Duration = Duration::from_secs(10); // 写数据 / 改窗口超时：网络半死时不让 IPC 永久挂起
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5); // 关停各步上限：对端已掉线也要能收尾
const PTY_TERM: &str = "xterm-256color"; // 申请 PTY 的终端类型：xterm 序列最通用，前端 xterm.js 也认
const PTY_MIN_DIMENSION: u32 = 1; // PTY 尺寸下界：0 列 / 0 行会被部分 sshd 直接拒绝
const PTY_MAX_DIMENSION: u32 = 1000; // PTY 尺寸上界：正常终端不会超过四位数，钳住异常值防止打崩 sshd
const SSH_EXTENDED_DATA_STDERR: u32 = 1; // RFC 4254 §5.2：扩展数据 ext=1 是 stderr
const FINGERPRINT_MISSING: &str = "unknown"; // 握手没回填指纹时的占位：如实写「未知」，不编造值
const DISCONNECT_DESCRIPTION: &str = "smartlink ssh pty closed"; // 主动断开时给对端的描述，协议要求非空
const DISCONNECT_LANGUAGE_TAG: &str = "en"; // 断开消息的语言标签，协议要求非空
const DEAD_SESSION_RETENTION: Duration = Duration::from_secs(60); // 死会话在表里的保留期：够前端把尾部输出拉完，再长就是白占内存

/// russh 客户端处理器：接受任意主机公钥，只把真实握手得到的 SHA256 指纹回填到共享槽位。
struct FingerprintHandler {
    fingerprint: Arc<Mutex<Option<String>>>, // 握手时写入；Display 自带 `SHA256:` 前缀，握手没跑到就是 None
}

impl Handler for FingerprintHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_key.public_key().fingerprint(HashAlg::Sha256).to_string();
        if let Ok(mut slot) = self.fingerprint.lock() {
            *slot = Some(fingerprint);
        }
        Ok(true) // 单用户本机工具的明确决策：不做 known_hosts 校验，用日志留痕替代交互确认
    }
}

/// 滚动输出窗口：`data[0]` 的绝对偏移是 `base`，下一个待写位置是 `end`。
/// 超出保留窗口的旧字节直接丢弃并推进 `base`，游标语义因此始终是「绝对字节流」。
struct OutputBuffer {
    data: Vec<u8>, // 仍保留的输出字节，长度不超过 OUTPUT_RETAIN_BYTES
    base: u64,     // data[0] 在整个会话字节流里的绝对偏移
    end: u64,      // 已写入的总字节数，也是下一次 read 的自然游标
}

impl OutputBuffer {
    fn new() -> Self {
        Self { data: Vec::new(), base: 0, end: 0 }
    }

    /// 追加一段远端输出，并把超出保留窗口的头部裁掉。
    fn append(&mut self, chunk: &[u8]) {
        self.data.extend_from_slice(chunk);
        self.end += chunk.len() as u64;
        let overflow = self.data.len().saturating_sub(OUTPUT_RETAIN_BYTES);
        if overflow > 0 {
            self.data.drain(..overflow);
            self.base += overflow as u64;
        }
    }

    /// 从绝对游标拉增量，返回 `(本次字节, 下一次游标)`。
    /// `cursor < base`：旧字节已被裁掉，从窗口起点返回（前端会看到跳变但不阻塞）。
    /// `cursor > end`：游标超前（会话被重建过），返回空并把游标拉回 `end` 重新对齐。
    fn read_from(&self, cursor: u64) -> (Vec<u8>, u64) {
        if cursor > self.end {
            return (Vec::new(), self.end);
        }
        let start = cursor.max(self.base);
        let offset = (start - self.base) as usize;
        let take = self.data.len().saturating_sub(offset).min(READ_CHUNK_MAX_BYTES);
        (self.data[offset..offset + take].to_vec(), start + take as u64)
    }
}

/// 一条活着的 PTY 会话：连接句柄 + 通道写半边 + 输出窗口 + 存活旗标。
struct PtySession {
    alive: AtomicBool, // 读循环是否还在跑；远端 EOF / CLOSE 或通道出错都会翻成 false
    dead_since: Mutex<Option<Instant>>, // 首次翻成断开的时刻；懒清理据此判断是否已过保留期
    output: Mutex<OutputBuffer>, // 终端输出窗口：读循环写，SshPtyManager::read 读
    write_half: ChannelWriteHalf<client::Msg>, // 通道写半边：写 stdin、改窗口、发 EOF/CLOSE 都走它
    handle: Handle<FingerprintHandler>, // 整条 SSH 连接：必须活到会话关闭，drop 即断 TCP
}

impl PtySession {
    fn mark_dead(&self) {
        self.alive.store(false, Ordering::Relaxed); // 幂等：读循环与 close 都可能调
        // 只记第一次断开时刻：重复调用（读循环 + close）不能把保留期往后推。
        if let Ok(mut slot) = self.dead_since.lock() {
            slot.get_or_insert_with(Instant::now);
        }
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// 已断开多久；还活着时返回 None。锁只在拷贝时间点时持有。
    fn dead_for(&self) -> Option<Duration> {
        let since = self.dead_since.lock().ok().and_then(|slot| *slot)?;
        Some(Instant::now().saturating_duration_since(since))
    }
}

/// 死会话是否已过保留期；拆成纯函数便于单测。
fn dead_session_expired(dead_for: Option<Duration>, retention: Duration) -> bool {
    dead_for.is_some_and(|elapsed| elapsed >= retention)
}

/// 进程内 PTY 会话表。会话 id 由上层（远程会话表）分配，这里只负责登记与收尾。
pub struct SshPtyManager {
    sessions: Mutex<HashMap<u64, Arc<PtySession>>>, // 取 Arc 后立刻放锁，绝不在持锁期间 await
}

impl Default for SshPtyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SshPtyManager {
    /// 建一个空会话表；不建连接、不 spawn 任务。
    pub fn new() -> Self {
        Self { sessions: Mutex::new(HashMap::new()) }
    }

    /// 建连 → 密码认证 → 开 session 通道 → request_pty → shell，成功后 spawn 读循环。
    pub async fn open(
        &self,
        session_id: u64,
        host: &str,
        port: u16,
        username: &str,
        password: &str,
        cols: u32,
        rows: u32,
    ) -> Result<(), SshError> {
        let cols = clamp_dimension(cols);
        let rows = clamp_dimension(rows);
        info!(
            target: REMOTE_LOG_TARGET,
            session_id, host, port, username, cols, rows, "SSH PTY 会话建立开始"
        );

        let fingerprint = Arc::new(Mutex::new(None));
        let handler = FingerprintHandler { fingerprint: Arc::clone(&fingerprint) };
        let mut handle = client::connect(Arc::new(Config::default()), (host, port), handler)
            .await
            .map_err(|error| {
                SshError::new(SSH_CONNECT_FAILED, format!("连接 {host}:{port} 失败: {error}"))
            })?;

        let auth_result =
            handle.authenticate_password(username, password).await.map_err(|error| {
                SshError::new(SSH_AUTH_FAILED, format!("密码认证请求失败: {error}"))
            })?;
        if !auth_result.success() {
            return Err(SshError::new(
                SSH_AUTH_FAILED,
                format!("用户 {username} 认证被服务器拒绝"),
            ));
        }

        let channel = handle.channel_open_session().await.map_err(|error| {
            SshError::new(SSH_CHANNEL_FAILED, format!("打开 SSH 会话通道失败: {error}"))
        })?;
        // 像素尺寸传 0：字符终端不消费它，只有图形协议才需要。
        channel.request_pty(false, PTY_TERM, cols, rows, 0, 0, &[]).await.map_err(|error| {
            SshError::new(SSH_CHANNEL_FAILED, format!("申请 PTY 失败: {error}"))
        })?;
        channel.request_shell(true).await.map_err(|error| {
            SshError::new(SSH_CHANNEL_FAILED, format!("申请交互 shell 失败: {error}"))
        })?;

        let (read_half, write_half) = channel.split();
        let fingerprint_text = fingerprint
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .unwrap_or_else(|| FINGERPRINT_MISSING.to_owned());
        info!(
            target: REMOTE_LOG_TARGET,
            session_id, host, port, username, cols, rows, fingerprint = %fingerprint_text,
            "SSH PTY 会话已建立"
        );

        let session = Arc::new(PtySession {
            alive: AtomicBool::new(true),
            dead_since: Mutex::new(None),
            output: Mutex::new(OutputBuffer::new()),
            write_half,
            handle,
        });
        // 建新会话时顺手清掉过期死会话，否则断开的会话会一直占着连接句柄和 1 MiB 缓冲。
        let mut sessions = self.lock_sessions();
        self.prune_dead_locked(&mut sessions);
        // 同一会话 id 被重复 open 时旧连接必须顶掉，否则表里会漏一条没人能关的连接。
        if let Some(previous) = sessions.insert(session_id, Arc::clone(&session)) {
            previous.mark_dead();
            warn!(target: REMOTE_LOG_TARGET, session_id, "会话 id 重复 open，旧连接已被替换");
        }
        drop(sessions);
        tokio::spawn(run_read_loop(Arc::downgrade(&session), read_half));
        Ok(())
    }

    /// 从绝对字节游标拉增量；返回 `(bytes, next_cursor)`。
    pub async fn read(&self, session_id: u64, cursor: u64) -> Result<(Vec<u8>, u64), SshError> {
        let session = self.get(session_id)?;
        // 锁只覆盖一次切片拷贝，出作用域即放，不跨任何 await。
        let result = session
            .output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .read_from(cursor);
        // 已断开且这份游标之后确实没有剩余输出：报错比回空更能让调用方知道会话没了，
        // 也不影响「先读完缓冲、再收到断开」的顺序。
        if result.0.is_empty() && cursor >= result.1 && !session.is_alive() {
            return Err(SshError::new(
                SSH_CHANNEL_FAILED,
                format!("SSH 会话 {session_id} 已断开，且没有更多输出"),
            ));
        }
        Ok(result)
    }

    /// 把键盘输入写进远端 stdin。
    pub async fn write(&self, session_id: u64, data: &[u8]) -> Result<(), SshError> {
        let session = self.get(session_id)?;
        if !session.is_alive() {
            return Err(SshError::new(SSH_CHANNEL_FAILED, format!("SSH 会话 {session_id} 已断开")));
        }
        match tokio_timeout(WRITE_TIMEOUT, session.write_half.data_bytes(data.to_vec())).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                Err(SshError::new(SSH_CHANNEL_FAILED, format!("写入终端失败: {error}")))
            }
            Err(_) => {
                warn!(target: REMOTE_LOG_TARGET, session_id, "SSH PTY 写入超时");
                Err(SshError::new(SSH_TIMEOUT, "写入终端超时"))
            }
        }
    }

    /// 通知远端终端改尺寸；入参顺序是 `(rows, cols)`，russh 要的是 `(cols, rows)`。
    pub async fn resize(&self, session_id: u64, rows: u32, cols: u32) -> Result<(), SshError> {
        let cols = clamp_dimension(cols);
        let rows = clamp_dimension(rows);
        let session = self.get(session_id)?;
        if !session.is_alive() {
            return Err(SshError::new(SSH_CHANNEL_FAILED, format!("SSH 会话 {session_id} 已断开")));
        }
        match tokio_timeout(WRITE_TIMEOUT, session.write_half.window_change(cols, rows, 0, 0)).await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                Err(SshError::new(SSH_CHANNEL_FAILED, format!("调整终端尺寸失败: {error}")))
            }
            Err(_) => Err(SshError::new(SSH_TIMEOUT, "调整终端尺寸超时")),
        }
    }

    /// 幂等关闭：先 EOF / 关通道 / 断开连接，再移除登记；没登记过也返回 Ok。
    pub async fn close(&self, session_id: u64) -> Result<(), SshError> {
        let Some(session) = self.lock_sessions().remove(&session_id) else {
            return Ok(());
        };
        session.mark_dead();
        let write_half = &session.write_half;
        shutdown_step(session_id, "eof", write_half.eof()).await;
        shutdown_step(session_id, "close", write_half.close()).await;
        shutdown_step(
            session_id,
            "disconnect",
            session.handle.disconnect(
                Disconnect::ByApplication,
                DISCONNECT_DESCRIPTION,
                DISCONNECT_LANGUAGE_TAG,
            ),
        )
        .await;
        info!(target: REMOTE_LOG_TARGET, session_id, "SSH PTY 会话已关闭");
        Ok(())
    }

    /// 读循环是否还活着；会话不存在（从未 open 或已 close）一律 false。
    pub fn is_alive(&self, session_id: u64) -> bool {
        self.lock_sessions().get(&session_id).map(|session| session.is_alive()).unwrap_or(false)
    }

    /// 取一条会话的 Arc；锁在本函数返回前就释放。
    fn get(&self, session_id: u64) -> Result<Arc<PtySession>, SshError> {
        let mut sessions = self.lock_sessions();
        self.prune_dead_locked(&mut sessions);
        sessions.get(&session_id).cloned().ok_or_else(|| {
            SshError::new(SSH_CHANNEL_FAILED, format!("SSH 会话 {session_id} 不存在"))
        })
    }

    /// 清掉已断且超过保留期的会话；调用方必须已持有 `sessions` 锁。
    /// 返回清理条数，便于日志确认回收真的发生了。
    fn prune_dead_locked(&self, sessions: &mut HashMap<u64, Arc<PtySession>>) -> usize {
        let before = sessions.len();
        sessions
            .retain(|_, session| !dead_session_expired(session.dead_for(), DEAD_SESSION_RETENTION));
        let pruned = before - sessions.len();
        if pruned > 0 {
            info!(target: REMOTE_LOG_TARGET, pruned, "已清理过期断开的 SSH PTY 会话");
        }
        pruned
    }

    /// 统一取锁入口：Mutex 中毒时继续用内部数据，不让一次 panic 永久废掉整张会话表。
    fn lock_sessions(&self) -> MutexGuard<'_, HashMap<u64, Arc<PtySession>>> {
        self.sessions.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 关停阶段的一步：超时或失败都只告警，因为幂等关闭的语义是「尽力收尾」。
async fn shutdown_step<F: std::future::Future<Output = Result<(), russh::Error>>>(
    session_id: u64,
    step: &'static str,
    future: F,
) {
    match tokio_timeout(SHUTDOWN_TIMEOUT, future).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            warn!(target: REMOTE_LOG_TARGET, session_id, step, error = %error, "关闭步骤失败，忽略")
        }
        Err(_) => warn!(target: REMOTE_LOG_TARGET, session_id, step, "关闭步骤超时，忽略"),
    }
}

/// 后台读循环：按到达顺序把 stdout 与 stderr 追加进同一个窗口，EOF/CLOSE 或通道关闭即退出。
/// 只持 `Weak` 引用：会话被移出登记表后循环自然停，不会和连接句柄互相拖住。
async fn run_read_loop(session: Weak<PtySession>, mut read_half: ChannelReadHalf) {
    while let Some(message) = read_half.wait().await {
        let Some(session) = session.upgrade() else { return };
        let mut output = session.output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match message {
            ChannelMsg::Data { data } => output.append(&data),
            // 终端语义下 stderr 也属于同一条字节流，必须与 stdout 混排保序。
            ChannelMsg::ExtendedData { data, ext } if ext == SSH_EXTENDED_DATA_STDERR => {
                output.append(&data)
            }
            ChannelMsg::Eof | ChannelMsg::Close => {
                drop(output);
                session.mark_dead();
                return;
            }
            // 其余消息（窗口调整、退出状态、未知扩展数据）都不进终端缓冲。
            _ => {}
        }
    }
    if let Some(session) = session.upgrade() {
        session.mark_dead();
    }
}

/// 把外部传入的 PTY 尺寸钳到 sshd 能接受的区间。
fn clamp_dimension(value: u32) -> u32 {
    value.clamp(PTY_MIN_DIMENSION, PTY_MAX_DIMENSION)
}

#[cfg(test)]
mod tests;
