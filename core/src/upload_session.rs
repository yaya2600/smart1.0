//! 流式上传会话：把大文件按块写入 teamserver 临时文件，再按队列水位逐块入队。
//!
//! 为什么需要独立会话：
//! - 旧 `/agents/{id}/upload` 要求把整份文件 base64 放进一次 HTTP 请求，
//!   文件越大，WebView、HTTP 请求体和 teamserver 内存三处同时膨胀；
//! - 新流程把「接收文件」和「派发任务」解耦：HTTP 只负责把块落盘，
//!   后台泵按 4 MiB 粒度读回并入队，任一时刻内存里只有一块；
//! - 队列深度超过水位时暂停入队，避免 1000 个分块一次性压满 agent 队列。
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

use crate::agent_tasks::command_enc::random_u32;
use crate::agent_tasks::upload::{build_memfile_chunk_job, build_upload_final_job};
use crate::database::{Database, TransferStatus};
use crate::{AgentRegistry, UPLOAD_MEMFILE_CHUNK_BYTES};

/// 临时文件目录名，位于系统临时目录下。
const UPLOAD_SESSION_DIR: &str = "smartlink-uploads";

/// 会话空闲过期时间：24 小时。
///
/// 超过该时间仍未完成的上传视为放弃，启动清理时删除临时文件，
/// 避免异常退出留下永久垃圾。
const UPLOAD_SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// 单个上传会话允许的最大文件字节数：2 GiB。
///
/// 没有上限时，一次 init 就能声明一个 TB 级文件，后续磁盘写入不受控；
/// 2 GiB 覆盖常规载荷与工具包，超过则提示改用其它通道。
pub const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// 同时存在的上传会话上限：8 个。
///
/// 每个会话至少占一个临时文件与一条内存记录，且收发都串行，
/// 并发会话过多只会互相拖慢，还会放大临时目录占用。
pub const MAX_ACTIVE_UPLOAD_SESSIONS: usize = 8;

/// 临时目录内所有会话声明大小的总和上限：8 GiB。
///
/// 按「声明大小」而不是「已写入大小」统计：一旦允许超卖，攻击者可以
/// 声明 8 个 2 GiB 会话慢慢写满磁盘，配额就失去意义。
pub const MAX_UPLOAD_TEMP_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// 入队水位：队列中未派发任务低于该值时继续补块。
///
/// 64 块约 256 MiB 明文，足够覆盖一次 agent 轮询的派发量，
/// 又不会让队列长期占用过多内存。
pub const UPLOAD_QUEUE_LOW_WATERMARK: usize = 64;

/// 队列水位轮询间隔。
const UPLOAD_QUEUE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 进度落库节流间隔。
///
/// 数据库连接池只有 1 个连接，逐块写进度会与其它查询互相排队；
/// 每秒一次足以让界面进度平滑，又不影响正常读写。
const UPLOAD_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// 上传会话状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadSessionState {
    /// 正在接收 HTTP 分块。
    Receiving,
    /// 文件已收齐，后台泵正在入队。
    Running,
    /// agent 已回报上传成功。
    Completed,
    /// 失败，`error` 字段说明原因。
    Failed,
    /// 操作员主动取消。
    Cancelled,
}

impl UploadSessionState {
    /// 返回给前端的稳定字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Receiving => "receiving",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// 上传会话错误。
#[derive(Debug, Error)]
pub enum UploadSessionError {
    /// 会话不存在或已被清理。
    #[error("上传会话不存在")]
    NotFound,
    /// 会话属于其他操作员。
    #[error("上传会话属于其他操作员")]
    Forbidden,
    /// 会话不在接收分块阶段。
    #[error("上传会话当前不接受分块")]
    NotReceiving,
    /// 分块偏移不连续。
    #[error("分块偏移不匹配：期望 {expected}，实际 {actual}")]
    OffsetMismatch {
        /// 期望的偏移。
        expected: u64,
        /// 请求携带的偏移。
        actual: u64,
    },
    /// 分块超出声明大小。
    #[error("分块超出声明的文件大小")]
    ChunkOverflow,
    /// 文件尚未收齐。
    #[error("上传未完成：已收到 {received} / {total} 字节")]
    Incomplete {
        /// 已接收字节数。
        received: u64,
        /// 声明总字节数。
        total: u64,
    },
    /// 单个文件超过大小上限。
    #[error("文件大小 {size} 字节超过单次上传上限 {limit} 字节")]
    TooLarge {
        /// 请求声明的总字节数。
        size: u64,
        /// 单文件上限。
        limit: u64,
    },
    /// 活跃会话数已达上限。
    #[error("上传会话数已达上限 {limit} 个，请等现有上传结束后重试")]
    TooManySessions {
        /// 会话数上限。
        limit: usize,
    },
    /// 临时目录配额已被占满。
    #[error("上传临时空间不足：已用 {used} 字节，本次需要 {requested} 字节，上限 {limit} 字节")]
    QuotaExceeded {
        /// 已占用的声明字节数。
        used: u64,
        /// 本次请求声明的字节数。
        requested: u64,
        /// 总配额。
        limit: u64,
    },
    /// 本地文件 IO 错误。
    #[error("上传临时文件读写失败：{0}")]
    Io(#[from] std::io::Error),
}

/// 会话内部数据。字段仅供同模块与泵读取。
#[derive(Debug)]
struct UploadSession {
    upload_id: String,
    agent_id: u32,
    operator: String,
    remote_path: String,
    total_size: u64,
    received: u64,
    temp_path: PathBuf,
    memfile_id: u32,
    task_id: Option<String>,
    transfer_id: Option<i64>,
    enqueued_chunks: usize,
    total_chunks: usize,
    state: UploadSessionState,
    error: Option<String>,
    created_at: Instant,
}

/// 对外可见的会话快照。
#[derive(Clone, Debug, Serialize)]
pub struct UploadSessionView {
    /// 会话 id。
    pub upload_id: String,
    /// 目标 agent（十六进制字符串）。
    pub agent_id: String,
    /// 状态字符串，取值见 [`UploadSessionState::as_str`]。
    pub state: String,
    /// 声明总字节数。
    pub total_size: u64,
    /// 已接收字节数。
    pub received: u64,
    /// 单块字节数。
    pub chunk_size: u64,
    /// 分块总数（含最后的收尾任务）。
    pub total_chunks: usize,
    /// 已入队分块数。
    pub enqueued_chunks: usize,
    /// 关联 task id。
    pub task_id: Option<String>,
    /// 失败原因。
    pub error: Option<String>,
    /// 远端路径。
    pub remote_path: String,
}

impl UploadSession {
    fn view(&self) -> UploadSessionView {
        UploadSessionView {
            upload_id: self.upload_id.clone(),
            agent_id: format!("{:08X}", self.agent_id),
            state: self.state.as_str().to_owned(),
            total_size: self.total_size,
            received: self.received,
            chunk_size: u64::try_from(UPLOAD_MEMFILE_CHUNK_BYTES).unwrap_or(u64::MAX),
            total_chunks: self.total_chunks,
            enqueued_chunks: self.enqueued_chunks,
            task_id: self.task_id.clone(),
            error: self.error.clone(),
            remote_path: self.remote_path.clone(),
        }
    }
}

/// 泵读取会话所需的不可变快照（避免长时间持有会话锁）。
#[derive(Clone, Debug)]
pub struct UploadSessionSnapshot {
    /// 会话 id。
    pub upload_id: String,
    /// 目标 agent。
    pub agent_id: u32,
    /// 发起操作员。
    pub operator: String,
    /// 远端路径。
    pub remote_path: String,
    /// 临时文件路径。
    pub temp_path: PathBuf,
    /// 文件总字节数。
    pub total_size: u64,
    /// MemFile 标识，所有分块与收尾任务共用。
    pub memfile_id: u32,
    /// task id。
    pub task_id: Option<String>,
    /// 传输历史记录主键。
    pub transfer_id: Option<i64>,
    /// 分块总数（含收尾任务）。
    pub total_chunks: usize,
}

/// 上传会话表。
#[derive(Debug, Clone, Default)]
pub struct UploadSessionStore {
    sessions: Arc<Mutex<HashMap<String, UploadSession>>>,
    /// 运行中的入队泵任务句柄（按 upload_id 登记），取消 / 过期清理时主动中止。
    /// 用同步锁即可覆盖「登记/查询句柄」这一小段临界区，不跨 await 持有。
    pumps: Arc<std::sync::Mutex<HashMap<String, tokio::task::AbortHandle>>>,
}

impl UploadSessionStore {
    /// 新建空会话表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 创建一个新上传会话，并建立空的临时文件。
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        agent_id: u32,
        operator: String,
        remote_path: String,
        total_size: u64,
    ) -> Result<UploadSessionView, UploadSessionError> {
        // 先校验再落盘：任何一项超限都不应该产生临时文件，
        // 否则「拒绝请求」本身仍会消耗磁盘。
        if total_size > MAX_UPLOAD_BYTES {
            return Err(UploadSessionError::TooLarge { size: total_size, limit: MAX_UPLOAD_BYTES });
        }
        let mut sessions = self.sessions.lock().await;
        if sessions.len() >= MAX_ACTIVE_UPLOAD_SESSIONS {
            return Err(UploadSessionError::TooManySessions { limit: MAX_ACTIVE_UPLOAD_SESSIONS });
        }
        let reserved: u64 = sessions.values().map(|session| session.total_size).sum();
        if reserved.saturating_add(total_size) > MAX_UPLOAD_TEMP_BYTES {
            return Err(UploadSessionError::QuotaExceeded {
                used: reserved,
                requested: total_size,
                limit: MAX_UPLOAD_TEMP_BYTES,
            });
        }

        let directory = std::env::temp_dir().join(UPLOAD_SESSION_DIR);
        tokio::fs::create_dir_all(&directory).await?;
        let upload_id = Uuid::new_v4().simple().to_string();
        let temp_path = directory.join(format!("{upload_id}.part"));
        // `create_new` 保证不会覆盖同名残留文件；uuid 冲突概率可忽略。
        let file =
            tokio::fs::OpenOptions::new().write(true).create_new(true).open(&temp_path).await?;
        drop(file);

        // 分块数向上取整；即使 0 字节文件也保留 1 个收尾任务。
        let chunk_count =
            total_size.div_ceil(u64::try_from(UPLOAD_MEMFILE_CHUNK_BYTES).unwrap_or(1));
        let total_chunks = usize::try_from(chunk_count).unwrap_or(usize::MAX).saturating_add(1);
        let session = UploadSession {
            upload_id: upload_id.clone(),
            agent_id,
            operator,
            remote_path,
            total_size,
            received: 0,
            temp_path,
            memfile_id: random_u32(),
            task_id: None,
            transfer_id: None,
            enqueued_chunks: 0,
            total_chunks,
            state: UploadSessionState::Receiving,
            error: None,
            created_at: Instant::now(),
        };
        let view = session.view();
        sessions.insert(upload_id, session);
        Ok(view)
    }

    /// 追加一块数据。
    ///
    /// 要求 `offset` 与已接收字节数完全一致，保证文件顺序；
    /// 并发乱序请求会被拒绝，前端必须串行发送。
    pub async fn append_chunk(
        &self,
        upload_id: &str,
        operator: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<UploadSessionView, UploadSessionError> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(upload_id).ok_or(UploadSessionError::NotFound)?;
        if session.operator != operator {
            return Err(UploadSessionError::Forbidden);
        }
        if session.state != UploadSessionState::Receiving {
            return Err(UploadSessionError::NotReceiving);
        }
        if offset != session.received {
            return Err(UploadSessionError::OffsetMismatch {
                expected: session.received,
                actual: offset,
            });
        }
        let incoming = u64::try_from(data.len()).unwrap_or(u64::MAX);
        if session.received.saturating_add(incoming) > session.total_size {
            return Err(UploadSessionError::ChunkOverflow);
        }
        let mut file = tokio::fs::OpenOptions::new().append(true).open(&session.temp_path).await?;
        file.write_all(data).await?;
        file.flush().await?;
        session.received = session.received.saturating_add(incoming);
        Ok(session.view())
    }

    /// 校验文件已收齐并切换到 `running`，返回泵所需快照。
    pub async fn prepare_commit(
        &self,
        upload_id: &str,
        operator: &str,
    ) -> Result<UploadSessionView, UploadSessionError> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(upload_id).ok_or(UploadSessionError::NotFound)?;
        if session.operator != operator {
            return Err(UploadSessionError::Forbidden);
        }
        if session.received != session.total_size {
            return Err(UploadSessionError::Incomplete {
                received: session.received,
                total: session.total_size,
            });
        }
        session.state = UploadSessionState::Running;
        Ok(session.view())
    }

    /// 绑定 task id 与传输历史主键。
    pub async fn attach_task(
        &self,
        upload_id: &str,
        task_id: &str,
        transfer_id: Option<i64>,
    ) -> Result<(), UploadSessionError> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(upload_id).ok_or(UploadSessionError::NotFound)?;
        session.task_id = Some(task_id.to_owned());
        session.transfer_id = transfer_id;
        Ok(())
    }

    /// 仅绑定传输历史主键（init 阶段还没有 task id）。
    pub async fn set_transfer_id(
        &self,
        upload_id: &str,
        transfer_id: Option<i64>,
    ) -> Result<(), UploadSessionError> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions.get_mut(upload_id).ok_or(UploadSessionError::NotFound)?;
        session.transfer_id = transfer_id;
        Ok(())
    }

    /// 记录已入队分块数。
    pub async fn mark_enqueued(&self, upload_id: &str, enqueued: usize) {
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get_mut(upload_id) {
            session.enqueued_chunks = enqueued;
        }
    }

    /// 读取会话快照。
    pub async fn view(&self, upload_id: &str) -> Result<UploadSessionView, UploadSessionError> {
        let sessions = self.sessions.lock().await;
        sessions.get(upload_id).map(UploadSession::view).ok_or(UploadSessionError::NotFound)
    }

    /// 读取泵所需快照。
    pub async fn snapshot(
        &self,
        upload_id: &str,
    ) -> Result<UploadSessionSnapshot, UploadSessionError> {
        let sessions = self.sessions.lock().await;
        let session = sessions.get(upload_id).ok_or(UploadSessionError::NotFound)?;
        Ok(UploadSessionSnapshot {
            upload_id: session.upload_id.clone(),
            agent_id: session.agent_id,
            operator: session.operator.clone(),
            remote_path: session.remote_path.clone(),
            temp_path: session.temp_path.clone(),
            total_size: session.total_size,
            memfile_id: session.memfile_id,
            task_id: session.task_id.clone(),
            transfer_id: session.transfer_id,
            total_chunks: session.total_chunks,
        })
    }

    /// 判断是否已请求取消。
    ///
    /// 会话被 `cancel` 或过期清理移除后同样视为已取消：后台泵必须停止，
    /// 不能因为表里查不到会话就继续入队。
    pub async fn is_cancelled(&self, upload_id: &str) -> bool {
        let sessions = self.sessions.lock().await;
        sessions.get(upload_id).is_none_or(|session| session.state == UploadSessionState::Cancelled)
    }

    /// 登记一个运行中的入队泵；同一 upload 重复登记时中止旧泵，避免双写队列。
    fn register_pump(&self, upload_id: String, abort: tokio::task::AbortHandle) {
        let mut pumps = self.pumps.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(previous) = pumps.insert(upload_id, abort) {
            previous.abort();
        }
    }

    /// 中止指定 upload 的入队泵（不存在或已结束则忽略）。
    fn abort_pump(&self, upload_id: &str) {
        let handle =
            self.pumps.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(upload_id);
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    /// 停机时中止全部仍在运行的上传入队泵；幂等。
    pub fn shutdown(&self) {
        let handles = {
            let mut pumps = self.pumps.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *pumps)
        };
        for handle in handles.into_values() {
            handle.abort();
        }
    }

    /// 标记完成，并删除临时文件。
    pub async fn mark_completed(&self, upload_id: &str) {
        let temp_path = {
            let mut sessions = self.sessions.lock().await;
            match sessions.get_mut(upload_id) {
                Some(session) => {
                    session.state = UploadSessionState::Completed;
                    Some(session.temp_path.clone())
                }
                None => None,
            }
        };
        if let Some(path) = temp_path
            && let Err(error) = tokio::fs::remove_file(&path).await
        {
            warn!(path = %path.display(), %error, "删除上传临时文件失败");
        }
    }

    /// 标记失败。
    pub async fn mark_failed(&self, upload_id: &str, message: &str) {
        let mut sessions = self.sessions.lock().await;
        if let Some(session) = sessions.get_mut(upload_id) {
            session.state = UploadSessionState::Failed;
            session.error = Some(message.to_owned());
        }
    }

    /// 取消会话并删除临时文件；返回是否找到会话。
    pub async fn cancel(&self, upload_id: &str, operator: &str) -> Result<(), UploadSessionError> {
        let removed = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions.get(upload_id).ok_or(UploadSessionError::NotFound)?;
            if session.operator != operator {
                return Err(UploadSessionError::Forbidden);
            }
            let session = sessions.remove(upload_id).ok_or(UploadSessionError::NotFound)?;
            session.temp_path
        };
        // 先中止后台泵再删临时文件，避免泵在删除后继续读取或入队。
        self.abort_pump(upload_id);
        if let Err(error) = tokio::fs::remove_file(&removed).await {
            warn!(path = %removed.display(), %error, "删除取消上传的临时文件失败");
        }
        Ok(())
    }

    /// 按 task id 查找会话 id。
    pub async fn find_by_task_id(&self, task_id: &str) -> Option<String> {
        let sessions = self.sessions.lock().await;
        sessions
            .iter()
            .find(|(_, session)| session.task_id.as_deref() == Some(task_id))
            .map(|(id, _)| id.clone())
    }

    /// 清理超过 TTL 的会话与临时文件。
    pub async fn cleanup_expired(&self) {
        let expired = {
            let mut sessions = self.sessions.lock().await;
            let mut expired = Vec::new();
            sessions.retain(|id, session| {
                if session.created_at.elapsed() > UPLOAD_SESSION_TTL {
                    expired.push((id.clone(), session.temp_path.clone()));
                    false
                } else {
                    true
                }
            });
            expired
        };
        for (id, path) in expired {
            info!(upload_id = %id, path = %path.display(), "清理过期的上传会话");
            self.abort_pump(&id);
            if let Err(error) = tokio::fs::remove_file(&path).await {
                warn!(path = %path.display(), %error, "删除过期上传临时文件失败");
            }
        }
    }
}

/// 上传入队泵所需的进程内依赖集合。
///
/// 单进程架构下不再有全局 `TeamserverState`，改为显式传依赖：
/// 泵只读注册表队列深度、写传输进度、读写上传会话表，三者都按值克隆传入。
#[derive(Clone, Debug)]
pub struct UploadPumpContext {
    /// agent 注册表：查询队列深度、入队分块任务。
    pub registry: AgentRegistry,
    /// 数据库：写传输进度与失败状态。
    pub database: Database,
    /// 上传会话表：读快照、判取消、标记进度。
    pub sessions: UploadSessionStore,
}

/// 启动后台入队泵。
///
/// 泵不持有 HTTP 请求，也不收集整份文件；它逐块读临时文件、逐块入队，
/// 队列水位过高时休眠等待，因此内存占用与文件大小无关。
pub fn spawn_upload_pump(ctx: UploadPumpContext, upload_id: String) {
    let sessions = ctx.sessions.clone();
    let pump_key = upload_id.clone();
    let join = tokio::spawn(async move {
        if let Err(error) = run_upload_pump(&ctx, &upload_id).await {
            tracing::error!(upload_id = %upload_id, %error, "上传入队泵失败");
            ctx.sessions.mark_failed(&upload_id, &error).await;
            if let Ok(snapshot) = ctx.sessions.snapshot(&upload_id).await
                && let Some(transfer_id) = snapshot.transfer_id
            {
                let finished_at = now_rfc3339();
                if let Err(db_error) = ctx
                    .database
                    .transfers()
                    .update_status(
                        transfer_id,
                        TransferStatus::Failed,
                        Some(&error),
                        None,
                        Some(&finished_at),
                    )
                    .await
                {
                    warn!(%db_error, "写入上传失败状态失败");
                }
            }
        }
    });
    // 登记任务句柄，取消 / 过期清理 / store 停机时可主动中止并释放任务。
    sessions.register_pump(pump_key, join.abort_handle());
}

/// 泵主体：按块入队，最后追加收尾任务。
async fn run_upload_pump(ctx: &UploadPumpContext, upload_id: &str) -> Result<(), String> {
    let snapshot = ctx.sessions.snapshot(upload_id).await.map_err(|error| error.to_string())?;
    let task_id = snapshot.task_id.clone().ok_or_else(|| "上传会话缺少 task id".to_owned())?;
    let request_id = u32::from_str_radix(task_id.trim(), 16)
        .map_err(|_| format!("task id `{task_id}` 不是合法十六进制"))?;
    let created_at = now_rfc3339();
    let command_line = format!("upload {} (streamed via master)", snapshot.remote_path);

    let mut file = tokio::fs::File::open(&snapshot.temp_path)
        .await
        .map_err(|error| format!("打开上传临时文件失败：{error}"))?;
    let mut buffer = vec![0u8; UPLOAD_MEMFILE_CHUNK_BYTES];
    let mut offset: u64 = 0;
    let mut enqueued = 0usize;
    let mut last_progress = Instant::now();

    while offset < snapshot.total_size {
        if ctx.sessions.is_cancelled(upload_id).await {
            return Ok(());
        }
        wait_for_queue_capacity(&ctx.registry, snapshot.agent_id, upload_id, ctx).await?;
        // 等待水位期间可能收到取消请求，入队前再确认一次。
        if ctx.sessions.is_cancelled(upload_id).await {
            return Ok(());
        }

        let remaining = snapshot.total_size - offset;
        let chunk_len = usize::try_from(remaining.min(UPLOAD_MEMFILE_CHUNK_BYTES as u64))
            .map_err(|_| "分块长度超出平台范围".to_owned())?;
        file.read_exact(&mut buffer[..chunk_len])
            .await
            .map_err(|error| format!("读取上传临时文件失败：{error}"))?;
        let job = build_memfile_chunk_job(
            snapshot.memfile_id,
            snapshot.total_size,
            &buffer[..chunk_len],
            &task_id,
            &created_at,
            &snapshot.operator,
            &command_line,
        )
        .map_err(|error| error.to_string())?;
        ctx.registry
            .enqueue_job(snapshot.agent_id, job)
            .await
            .map_err(|error| error.to_string())?;

        offset = offset.saturating_add(u64::try_from(chunk_len).unwrap_or(u64::MAX));
        enqueued = enqueued.saturating_add(1);
        ctx.sessions.mark_enqueued(upload_id, enqueued).await;

        // 进度落库节流：数据库只有一个连接，逐块写会拖慢其它请求。
        if last_progress.elapsed() >= UPLOAD_PROGRESS_INTERVAL {
            if let Some(transfer_id) = snapshot.transfer_id {
                let transferred = i64::try_from(offset).unwrap_or(i64::MAX);
                if let Err(error) =
                    ctx.database.transfers().update_progress(transfer_id, transferred).await
                {
                    warn!(%error, "写入上传进度失败");
                }
            }
            last_progress = Instant::now();
        }
    }

    // 收尾任务必须排在所有 MemFile 分块之后。
    let final_job = build_upload_final_job(
        snapshot.memfile_id,
        &snapshot.remote_path,
        request_id,
        &task_id,
        &created_at,
        &snapshot.operator,
        &command_line,
    )
    .map_err(|error| error.to_string())?;
    ctx.registry
        .enqueue_job(snapshot.agent_id, final_job)
        .await
        .map_err(|error| error.to_string())?;
    ctx.sessions.mark_enqueued(upload_id, snapshot.total_chunks).await;

    if let Some(transfer_id) = snapshot.transfer_id {
        let transferred = i64::try_from(snapshot.total_size).unwrap_or(i64::MAX);
        if let Err(error) = ctx.database.transfers().update_progress(transfer_id, transferred).await
        {
            warn!(%error, "写入上传完成进度失败");
        }
    }
    info!(upload_id = %upload_id, chunks = enqueued, "上传分块已全部入队");
    Ok(())
}

/// 等待队列深度降到水位以下；等待期间响应取消请求。
async fn wait_for_queue_capacity(
    registry: &AgentRegistry,
    agent_id: u32,
    upload_id: &str,
    ctx: &UploadPumpContext,
) -> Result<(), String> {
    loop {
        if ctx.sessions.is_cancelled(upload_id).await {
            return Ok(());
        }
        let depth = registry.queued_job_count(agent_id).await;
        if depth <= UPLOAD_QUEUE_LOW_WATERMARK {
            return Ok(());
        }
        tokio::time::sleep(UPLOAD_QUEUE_POLL_INTERVAL).await;
    }
}

/// 当前 UTC 时间的 RFC 3339 字符串。
fn now_rfc3339() -> String {
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;
    OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_else(|_| "unknown".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用操作员标识，模拟已通过鉴权的 API key。
    const OPERATOR: &str = "test-operator";

    /// 创建会话并返回会话 id 与临时文件路径。
    async fn create_session(store: &UploadSessionStore, total_size: u64) -> (String, PathBuf) {
        let view = store
            .create(0xABCD_EF01, OPERATOR.to_owned(), "C:\\Temp\\upload.bin".to_owned(), total_size)
            .await
            .expect("创建上传会话应成功");
        let snapshot = store.snapshot(&view.upload_id).await.expect("读取快照应成功");
        (view.upload_id, snapshot.temp_path)
    }

    #[tokio::test]
    async fn create_rejects_file_over_limit() {
        let store = UploadSessionStore::new();
        let error = store
            .create(
                0xABCD_EF01,
                OPERATOR.to_owned(),
                "/tmp/big.bin".to_owned(),
                MAX_UPLOAD_BYTES + 1,
            )
            .await
            .expect_err("超过单文件上限必须被拒绝");
        assert!(matches!(error, UploadSessionError::TooLarge { .. }));
        // 被拒绝的请求不能留下临时文件记录。
        assert!(store.sessions.lock().await.is_empty());
    }

    #[tokio::test]
    async fn create_rejects_when_session_table_full() {
        let store = UploadSessionStore::new();
        for index in 0..MAX_ACTIVE_UPLOAD_SESSIONS {
            store
                .create(0xABCD_EF01, OPERATOR.to_owned(), format!("/tmp/{index}.bin"), 0)
                .await
                .expect("未达上限前应创建成功");
        }
        let error = store
            .create(0xABCD_EF01, OPERATOR.to_owned(), "/tmp/one-more.bin".to_owned(), 0)
            .await
            .expect_err("会话数达上限必须被拒绝");
        assert!(matches!(error, UploadSessionError::TooManySessions { .. }));
    }

    #[tokio::test]
    async fn create_rejects_when_temp_quota_exceeded() {
        let store = UploadSessionStore::new();
        // 每个会话声明到单文件上限，四个正好用满 8 GiB 配额。
        for index in 0..4u32 {
            store
                .create(
                    0xABCD_EF01,
                    OPERATOR.to_owned(),
                    format!("/tmp/quota-{index}.bin"),
                    MAX_UPLOAD_BYTES,
                )
                .await
                .expect("未超配额前应创建成功");
        }
        let error = store
            .create(0xABCD_EF01, OPERATOR.to_owned(), "/tmp/over-quota.bin".to_owned(), 1)
            .await
            .expect_err("超出临时空间配额必须被拒绝");
        assert!(matches!(error, UploadSessionError::QuotaExceeded { .. }));
    }

    #[tokio::test]
    async fn append_rejects_non_contiguous_offset() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 8).await;
        store.append_chunk(&upload_id, OPERATOR, 0, b"abcd").await.expect("首块应成功");
        let error = store
            .append_chunk(&upload_id, OPERATOR, 0, b"abcd")
            .await
            .expect_err("重复偏移必须被拒绝");
        assert!(matches!(error, UploadSessionError::OffsetMismatch { expected: 4, actual: 0 }));
    }

    #[tokio::test]
    async fn append_rejects_chunk_past_declared_size() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 4).await;
        let error = store
            .append_chunk(&upload_id, OPERATOR, 0, b"abcde")
            .await
            .expect_err("超出声明大小的分块必须被拒绝");
        assert!(matches!(error, UploadSessionError::ChunkOverflow));
        // 被拒绝的分块不能改变已接收字节数。
        let view = store.view(&upload_id).await.expect("读取会话应成功");
        assert_eq!(view.received, 0);
    }

    #[tokio::test]
    async fn commit_requires_all_bytes_received() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 8).await;
        store.append_chunk(&upload_id, OPERATOR, 0, b"abcd").await.expect("首块应成功");
        let error = store
            .prepare_commit(&upload_id, OPERATOR)
            .await
            .expect_err("未收齐时 commit 必须被拒绝");
        assert!(matches!(error, UploadSessionError::Incomplete { received: 4, total: 8 }));
    }

    #[tokio::test]
    async fn commit_accepts_complete_file_and_switches_state() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 4).await;
        store.append_chunk(&upload_id, OPERATOR, 0, b"data").await.expect("分块应成功");
        let view = store.prepare_commit(&upload_id, OPERATOR).await.expect("收齐后 commit 应成功");
        assert_eq!(view.state, UploadSessionState::Running.as_str());
        // 已进入 running 的会话不再接收新分块。
        let error = store
            .append_chunk(&upload_id, OPERATOR, 4, b"more")
            .await
            .expect_err("running 状态必须拒绝分块");
        assert!(matches!(error, UploadSessionError::NotReceiving));
    }

    #[tokio::test]
    async fn cancel_deletes_temp_file_and_session() {
        let store = UploadSessionStore::new();
        let (upload_id, temp_path) = create_session(&store, 4).await;
        assert!(temp_path.exists(), "创建会话时必须建立临时文件");
        store.cancel(&upload_id, OPERATOR).await.expect("取消应成功");
        assert!(!temp_path.exists(), "取消后必须删除临时文件");
        assert!(matches!(store.view(&upload_id).await, Err(UploadSessionError::NotFound)));
        assert!(store.is_cancelled(&upload_id).await, "取消并移除会话后泵必须看到取消状态");
    }

    #[tokio::test]
    async fn cancel_aborts_registered_upload_pump() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 4).await;
        let pump = tokio::spawn(std::future::pending::<()>());
        store.register_pump(upload_id.clone(), pump.abort_handle());

        store.cancel(&upload_id, OPERATOR).await.expect("取消应成功");

        tokio::time::timeout(Duration::from_secs(1), async {
            while !pump.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("取消上传必须中止后台入队泵任务");
    }

    #[tokio::test]
    async fn cancel_rejects_other_operator() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 4).await;
        let error =
            store.cancel(&upload_id, "other-operator").await.expect_err("其他操作员不能取消会话");
        assert!(matches!(error, UploadSessionError::Forbidden));
    }

    #[tokio::test]
    async fn append_rejects_other_operator() {
        let store = UploadSessionStore::new();
        let (upload_id, _temp_path) = create_session(&store, 4).await;
        let error = store
            .append_chunk(&upload_id, "other-operator", 0, b"data")
            .await
            .expect_err("其他操作员不能写入分块");
        assert!(matches!(error, UploadSessionError::Forbidden));
    }
}
