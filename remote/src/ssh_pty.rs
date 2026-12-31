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
use tokio::sync::{broadcast, watch};
use tokio::time::timeout as tokio_timeout;
use tracing::{info, warn};

use super::REMOTE_LOG_TARGET;
use super::ssh::{SSH_AUTH_FAILED, SSH_CHANNEL_FAILED, SSH_CONNECT_FAILED, SSH_TIMEOUT, SshError};

const OUTPUT_RETAIN_BYTES: usize = 1 << 20; // 远端输出保留窗口 1 MiB：终端回看够用，再大只会推高 IPC 拷贝成本
const READ_CHUNK_MAX_BYTES: usize = 64 * 1024; // 单次 read 上限 64 KiB：一次 IPC 抢太多字节会把 UI 拖死
const BROADCAST_CAPACITY: usize = 256; // 推送广播队列容量：吸收突发输出，慢消费者 Lagged 时按游标回补
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10); // TCP + SSH 握手预算，防黑洞主机永久挂死 remote_open
const AUTH_TIMEOUT: Duration = Duration::from_secs(10); // 密码认证预算
const OPEN_TIMEOUT: Duration = Duration::from_secs(10); // 开通道 / 申请 PTY / 申请 shell 单步预算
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

/// 一段按序产出的 PTY 原始字节及其在会话字节流中的结束游标。
#[derive(Debug, Clone)]
pub struct PtyOutputChunk {
    /// 本段原始字节（stdout 与 stderr 按到达顺序混排）。
    pub bytes: Arc<[u8]>,
    /// 本段结束后的绝对字节游标，用于衔接历史快照与实时广播，避免重复或漏字节。
    pub end_cursor: u64,
}

/// PTY 实时推送事件。
#[derive(Debug, Clone)]
pub enum PtyStreamEvent {
    /// 远端新产出一块终端字节流。
    Data(PtyOutputChunk),
    /// 远端会话已关闭或主动断开，订阅者可退出。
    Closed,
}

/// 一次 PTY 输出流订阅句柄：携带历史积压、后续广播接收端与代次取消信号。
pub struct PtySubscription {
    /// 订阅瞬间窗口内已有的历史分块（单块不超过 64 KiB），按序先发给前端。
    pub backlog: Vec<Vec<u8>>,
    /// `backlog` 覆盖到的绝对字节游标；后续只转发 `end_cursor` 大于该值的增量。
    pub cursor: u64,
    /// 订阅瞬间会话是否已结束；为 true 时发完 `backlog` 即可退出推送任务。
    pub closed: bool,
    /// 实时广播接收端；在锁内先于 `backlog` 拍摄注册，保证与历史无缝衔接。
    pub receiver: broadcast::Receiver<PtyStreamEvent>,
    /// 同会话重复订阅时的旧任务取消信号；`changed()` 返回即退出旧推送循环。
    pub cancel: watch::Receiver<u64>,
}

/// 从一个带结束游标的数据块里截出尚未发送过的尾部字节。
///
/// 历史快照与实时广播衔接、或 Lagged 回补时都走此函数，保证绝不重复发送同一字节。
pub fn slice_unseen_chunk(bytes: &[u8], end_cursor: u64, sent_cursor: u64) -> Option<&[u8]> {
    if bytes.is_empty() || end_cursor <= sent_cursor {
        return None;
    }
    let chunk_start = end_cursor.saturating_sub(bytes.len() as u64);
    let skip = sent_cursor.saturating_sub(chunk_start) as usize;
    if skip >= bytes.len() { None } else { Some(&bytes[skip..]) }
}

/// 给建连/认证/开壳单步挂统一超时，避免网络黑洞永久卡住 `remote_open`。
async fn await_open_step<T, F>(
    budget: Duration,
    timeout_message: &str,
    future: F,
) -> Result<T, SshError>
where
    F: std::future::Future<Output = T>,
{
    tokio_timeout(budget, future).await.map_err(|_| SshError::new(SSH_TIMEOUT, timeout_message))
}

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

    /// 追加一段远端输出，裁掉超出保留窗口的头部，并返回追加后的绝对结束游标。
    fn append(&mut self, chunk: &[u8]) -> u64 {
        self.data.extend_from_slice(chunk);
        self.end += chunk.len() as u64;
        let overflow = self.data.len().saturating_sub(OUTPUT_RETAIN_BYTES);
        if overflow > 0 {
            self.data.drain(..overflow);
            self.base += overflow as u64;
        }
        self.end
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

    /// 把 `cursor..end` 区间内所有尚未消费的字节按 64 KiB 分块取出，返回 `(分块列表, 新游标)`。
    fn read_all_from(&self, cursor: u64) -> (Vec<Vec<u8>>, u64) {
        if cursor >= self.end {
            return (Vec::new(), self.end);
        }
        let mut chunks = Vec::new();
        let mut next = cursor.max(self.base);
        while next < self.end {
            let (bytes, advanced) = self.read_from(next);
            if bytes.is_empty() || advanced <= next {
                break;
            }
            chunks.push(bytes);
            next = advanced;
        }
        (chunks, next)
    }
}

/// 一条活着的 PTY 会话：连接句柄 + 通道写半边 + 输出窗口 + 推送广播 + 存活旗标。
struct PtySession {
    alive: AtomicBool, // 读循环是否还在跑；远端 EOF / CLOSE 或通道出错都会翻成 false
    dead_since: Mutex<Option<Instant>>, // 首次翻成断开的时刻；懒清理据此判断是否已过保留期
    output: Mutex<OutputBuffer>, // 终端输出窗口：读循环写，SshPtyManager::read / subscribe 读
    output_tx: broadcast::Sender<PtyStreamEvent>, // 实时输出广播通道：在 output 锁内发送保序
    attach_gen: watch::Sender<u64>, // 订阅代次：重新挂接时递增以取消旧推送任务
    write_half: ChannelWriteHalf<client::Msg>, // 通道写半边：写 stdin、改窗口、发 EOF/CLOSE 都走它
    handle: Handle<FingerprintHandler>, // 整条 SSH 连接：必须活到会话关闭，drop 即断 TCP
    username: String,  // 建立该会话时认证的远端登录用户名：供同主机多账号复用判定
}

impl PtySession {
    fn mark_dead(&self) {
        let was_alive = self.alive.swap(false, Ordering::AcqRel); // 幂等：读循环与 close 都可能调
        // 只记第一次断开时刻：重复调用（读循环 + close）不能把保留期往后推。
        if let Ok(mut slot) = self.dead_since.lock() {
            slot.get_or_insert_with(Instant::now);
        }
        // 只在从活翻死那一次广播关闭事件，通知所有在线订阅者自然退出。
        if was_alive {
            let _ = self.output_tx.send(PtyStreamEvent::Closed);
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
        let connect_timeout_msg = format!("连接 {host}:{port} 超时");
        let mut handle = await_open_step(
            CONNECT_TIMEOUT,
            &connect_timeout_msg,
            client::connect(Arc::new(Config::default()), (host, port), handler),
        )
        .await?
        .map_err(|error| {
            SshError::new(SSH_CONNECT_FAILED, format!("连接 {host}:{port} 失败: {error}"))
        })?;

        let auth_result = await_open_step(
            AUTH_TIMEOUT,
            "密码认证超时",
            handle.authenticate_password(username, password),
        )
        .await?
        .map_err(|error| SshError::new(SSH_AUTH_FAILED, format!("密码认证请求失败: {error}")))?;
        if !auth_result.success() {
            return Err(SshError::new(
                SSH_AUTH_FAILED,
                format!("用户 {username} 认证被服务器拒绝"),
            ));
        }

        let channel =
            await_open_step(OPEN_TIMEOUT, "打开 SSH 会话通道超时", handle.channel_open_session())
                .await?
                .map_err(|error| {
                    SshError::new(SSH_CHANNEL_FAILED, format!("打开 SSH 会话通道失败: {error}"))
                })?;
        // 像素尺寸传 0：字符终端不消费它，只有图形协议才需要。
        await_open_step(
            OPEN_TIMEOUT,
            "申请 PTY 超时",
            channel.request_pty(false, PTY_TERM, cols, rows, 0, 0, &[]),
        )
        .await?
        .map_err(|error| SshError::new(SSH_CHANNEL_FAILED, format!("申请 PTY 失败: {error}")))?;
        await_open_step(OPEN_TIMEOUT, "申请交互 shell 超时", channel.request_shell(true))
            .await?
            .map_err(|error| {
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

        let (output_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (attach_gen, _) = watch::channel(0u64);
        let session = Arc::new(PtySession {
            alive: AtomicBool::new(true),
            dead_since: Mutex::new(None),
            output: Mutex::new(OutputBuffer::new()),
            output_tx,
            attach_gen,
            write_half,
            handle,
            username: username.to_owned(),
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

    /// 订阅指定会话的原始字节推送流：先在 `output` 锁内挂接广播并截取 `from_cursor` 后的历史积压，
    /// 保证历史快照与实时事件零缺口衔接；同会话重复订阅会自动递增代次取消旧推送任务。
    pub fn subscribe(
        &self,
        session_id: u64,
        from_cursor: u64,
    ) -> Result<PtySubscription, SshError> {
        let session = self.get(session_id)?;
        session.attach_gen.send_modify(|generation| *generation = generation.wrapping_add(1));
        let cancel = session.attach_gen.subscribe();
        let output = session.output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let receiver = session.output_tx.subscribe();
        let (backlog, cursor) = output.read_all_from(from_cursor);
        let closed = !session.is_alive();
        Ok(PtySubscription { backlog, cursor, closed, receiver, cancel })
    }

    /// 当广播消费者发生 `Lagged` 时，从滚动窗口按游标补齐遗漏字节分块。
    pub fn catch_up(
        &self,
        session_id: u64,
        from_cursor: u64,
    ) -> Result<(Vec<Vec<u8>>, u64), SshError> {
        let session = self.get(session_id)?;
        let output = session.output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(output.read_all_from(from_cursor))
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

    /// 判断已登记会话的登录用户名是否与给定用户名一致（SSH 用户名按 ASCII 大小写不敏感比对）。
    pub fn matches_user(&self, session_id: u64, username: &str) -> bool {
        let sessions = self.lock_sessions();
        sessions
            .get(&session_id)
            .is_some_and(|session| session.username.eq_ignore_ascii_case(username.trim()))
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
            ChannelMsg::Data { data } => {
                if !data.is_empty() {
                    let end_cursor = output.append(&data);
                    let _ = session.output_tx.send(PtyStreamEvent::Data(PtyOutputChunk {
                        bytes: Arc::<[u8]>::from(data.as_ref()),
                        end_cursor,
                    }));
                }
            }
            // 终端语义下 stderr 也属于同一条字节流，必须与 stdout 混排保序。
            ChannelMsg::ExtendedData { data, ext } if ext == SSH_EXTENDED_DATA_STDERR => {
                if !data.is_empty() {
                    let end_cursor = output.append(&data);
                    let _ = session.output_tx.send(PtyStreamEvent::Data(PtyOutputChunk {
                        bytes: Arc::<[u8]>::from(data.as_ref()),
                        end_cursor,
                    }));
                }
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
