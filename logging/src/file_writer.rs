//! 主进程文件日志写入器（按大小滚动）。
//!
//! 出库版必须能在没有控制台、stdout 被重定向丢失的情况下复盘现场，
//! 因此无论 profile 是否显式配置 `Teamserver.Logging.File`，主进程都默认
//! 在 **exe 同级 `logs/`** 落一份文件日志：
//!
//! * 命名：`<进程名>-YYYYMMDDHHMMSS-PPPPP.NN.log`
//!   - `YYYYMMDDHHMMSS` 为进程启动时的本地时间（取不到时退 UTC）；
//!   - `PPPPP` 为 5 位十进制 PID；
//!   - `NN` 为 `01..=20` 的滚动序号。
//! * 单文件写满 50 MB 切到下一个序号；写满 20 后回卷覆盖 01，
//!   形成固定磁盘上界 20 × 50 MB 的 FIFO 环。
//! * 目录建不出来时返回错误，由调用方决定是否降级，本模块绝不 panic。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use tokio::sync::broadcast;
use tracing_subscriber::fmt::MakeWriter;

/// 日志文件写入通知通道容量：日志高频写入时允许慢订阅方丢弃中间帧，只按最新信号增量拉取。
const LOG_NOTIFY_CHANNEL_CAPACITY: usize = 64;

/// 日志文件落盘通知：供 UI 日志页按事件即时增量读取，替代定时轮询。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFileNotification {
    /// 刚刚发生写入或滚动的日志文件名（纯文件名，不含目录）。
    pub file_name: String,
    /// 本次写入是否触发了滚动换新文件（`true` 时前端需刷新文件列表）。
    pub rolled: bool,
}

/// 进程级日志写入通知广播器（懒初始化；无订阅方时 `send` 直接丢弃，零额外开销）。
fn log_notify_sender() -> &'static broadcast::Sender<LogFileNotification> {
    static SENDER: OnceLock<broadcast::Sender<LogFileNotification>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, _) = broadcast::channel(LOG_NOTIFY_CHANNEL_CAPACITY);
        tx
    })
}

/// 订阅进程内文件日志的写入/滚动通知。
pub fn subscribe_log_notifications() -> broadcast::Receiver<LogFileNotification> {
    log_notify_sender().subscribe()
}

/// 发送一次非阻塞日志写入通知；没有任何订阅方时静默忽略。
fn notify_log_written(file_name: String, rolled: bool) {
    let _ = log_notify_sender().send(LogFileNotification { file_name, rolled });
}

/// 单个日志文件的大小上限：50 MB（与 AGENTS.md 日志规范一致）。
pub(super) const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// 保留的文件序号上限：写满 20 后回卷到 01。
const MAX_FILE_COUNT: u8 = 20;

/// 文件序号从 01 开始（`00` 表示尚未落盘）。
const FIRST_FILE_INDEX: u8 = 1;

/// 日志子目录名，固定放在 exe 同级。
pub(super) const LOG_DIR_NAME: &str = "logs";

/// 文件名与序号之间的分隔符。
const FILE_SUFFIX_SEPARATOR: char = '.';

/// 日志文件后缀。
const FILE_EXTENSION: &str = "log";

/// 取不到 exe 名称时使用的兜底进程名。
const FALLBACK_PROCESS_NAME: &str = "smartlink";

/// 进程级大小滚动写入器：所有线程共享一个文件句柄，靠互斥量串行化。
pub(super) struct SizeRollingWriter {
    /// 当前文件与写入进度。
    inner: Mutex<Inner>,
}

/// 当前文件句柄与写入进度。
struct Inner {
    /// 日志目录副本，滚动换文件时使用。
    dir: PathBuf,
    /// 文件名前缀副本，滚动换文件时使用。
    prefix: String,
    /// 当前序号（`01..=20`）。
    index: u8,
    /// 当前文件已写入字节数，用于判断是否触发滚动。
    written: u64,
    /// 单文件大小上限；生产固定为 [`MAX_FILE_BYTES`]，测试可注入小值。
    limit: u64,
    /// 当前打开的文件句柄。
    file: File,
}

impl SizeRollingWriter {
    /// 按指定目录、前缀与单文件上限创建写入器。
    pub(super) fn new(dir: &Path, prefix: &str, limit: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let file = open_log_file(dir, prefix, FIRST_FILE_INDEX)?;
        Ok(Self {
            inner: Mutex::new(Inner {
                dir: dir.to_path_buf(),
                prefix: prefix.to_string(),
                index: FIRST_FILE_INDEX,
                written: 0,
                limit,
                file,
            }),
        })
    }

    /// 锁中毒时继续使用内部数据：写不出日志也比 panic 掉主进程可接受。
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl SizeRollingWriter {
    /// 追加一段字节；`tracing` 的 `fmt` layer 与单测都走这里。
    fn write_bytes(&self, buf: &[u8]) -> io::Result<usize> {
        let (file_name, rolled) = {
            let mut inner = self.lock_inner();
            let rolled = inner.ensure_room(buf.len() as u64)?;
            inner.file.write_all(buf)?;
            inner.written = inner.written.saturating_add(buf.len() as u64);
            (inner.current_file_name(), rolled)
        };
        // 释放文件互斥锁后再发广播，避免与订阅端或其它日志线程形成锁竞争。
        notify_log_written(file_name, rolled);
        Ok(buf.len())
    }

    /// 把用户态缓冲交给操作系统；同步写入没有后台线程，flush 只做尽力保证。
    fn flush_bytes(&self) -> io::Result<()> {
        self.lock_inner().file.flush()
    }
}

/// `tracing_subscriber::fmt` 只接受 `MakeWriter`；共享同一个写入器即可，
/// 真正的串行化由内部互斥量完成，日志线程之间不会交错写坏行。
impl<'a> MakeWriter<'a> for SizeRollingWriter {
    type Writer = &'a SizeRollingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self
    }
}

impl Write for &SizeRollingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (*self).write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (*self).flush_bytes()
    }
}

impl Inner {
    /// 当前正在写入的纯文件名（如 `SmartLink-20261211-01234.01.log`）。
    fn current_file_name(&self) -> String {
        format!(
            "{}{FILE_SUFFIX_SEPARATOR}{:02}{FILE_SUFFIX_SEPARATOR}{FILE_EXTENSION}",
            self.prefix, self.index
        )
    }

    /// 确认当前文件还能容纳 `incoming` 字节；放不下就先滚动。
    ///
    /// 返回 `true` 表示本次发生了滚动换文件。
    /// `written == 0` 时即使单条记录超限也照写，避免「一条巨长日志
    /// 把滚动逻辑打成死循环」。
    fn ensure_room(&mut self, incoming: u64) -> io::Result<bool> {
        if self.written == 0 || self.written.saturating_add(incoming) <= self.limit {
            return Ok(false);
        }
        self.rotate()?;
        Ok(true)
    }

    /// 切到下一个序号文件；20 之后回卷到 01 并截断旧内容。
    fn rotate(&mut self) -> io::Result<()> {
        let next = if self.index >= MAX_FILE_COUNT { FIRST_FILE_INDEX } else { self.index + 1 };
        self.file = open_log_file(&self.dir, &self.prefix, next)?;
        self.index = next;
        self.written = 0;
        Ok(())
    }
}

/// 返回默认日志目录：可执行文件同级的 `logs/`。
///
/// `init_tracing` 与系统信息页共用这一处推导，避免两处各写一份路径算法后走样；
/// 取不到 exe 路径时退化到当前工作目录（与旧行为一致）。
pub fn default_log_directory() -> io::Result<PathBuf> {
    let base = match std::env::current_exe() {
        Ok(exe) => exe
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("exe 路径没有父目录"))?,
        Err(_) => std::env::current_dir()?,
    };
    Ok(base.join(LOG_DIR_NAME))
}

/// 默认文件名前缀：`<进程名>-<YYYYMMDDHHMMSS>-<PPPPP>`。
pub(super) fn default_log_prefix() -> String {
    compose_prefix(&current_process_name(), &local_timestamp(), std::process::id())
}

/// 纯函数版前缀拼装，便于单测固定时间与 PID。
fn compose_prefix(process_name: &str, timestamp: &str, pid: u32) -> String {
    format!("{process_name}-{timestamp}-{pid:05}")
}

/// 取当前进程名（去掉 `.exe` 后缀），并把文件名非法字符替换成 `_`。
fn current_process_name() -> String {
    let raw = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_else(|| FALLBACK_PROCESS_NAME.to_string());
    sanitize_component(&raw)
}

/// 清理文件名片段：只保留字母数字和 `-`/`_`，其余一律换成 `_`。
fn sanitize_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
        .collect();
    if cleaned.is_empty() { FALLBACK_PROCESS_NAME.to_string() } else { cleaned }
}

/// 本地时间戳 `YYYYMMDDHHMMSS`；本机时区取不到时退回 UTC。
fn local_timestamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// 拼出某个序号对应的完整文件名：`<prefix>.NN.log`。
fn file_name(prefix: &str, index: u8) -> String {
    format!("{prefix}{sep}{index:02}.{ext}", sep = FILE_SUFFIX_SEPARATOR, ext = FILE_EXTENSION)
}

/// 打开（或截断重建）指定序号的日志文件。
fn open_log_file(dir: &Path, prefix: &str, index: u8) -> io::Result<File> {
    let path = dir.join(file_name(prefix, index));
    OpenOptions::new().create(true).write(true).truncate(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 每个用例用独立临时目录，避免并发清理互相踩踏。
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("smartlink-file-log-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn prefix_and_file_name_follow_policy() {
        let prefix = compose_prefix("SmartLink", "20260102030405", 4321);
        assert_eq!(prefix, "SmartLink-20260102030405-04321");
        assert_eq!(file_name(&prefix, 1), "SmartLink-20260102030405-04321.01.log");
        assert_eq!(file_name(&prefix, 20), "SmartLink-20260102030405-04321.20.log");
    }

    #[test]
    fn timestamp_is_14_digits() {
        let ts = local_timestamp();
        assert_eq!(ts.len(), 14, "时间戳必须是 YYYYMMDDHHMMSS：{ts}");
        assert!(ts.chars().all(|c| c.is_ascii_digit()), "时间戳含非数字：{ts}");
    }

    #[test]
    fn sanitize_component_replaces_illegal_chars() {
        assert_eq!(sanitize_component("Smart Link:v2"), "Smart_Link_v2");
        assert_eq!(sanitize_component(""), FALLBACK_PROCESS_NAME);
    }

    #[test]
    fn write_lands_in_first_file() {
        let dir = temp_dir("write");
        let log =
            SizeRollingWriter::new(&dir, "p-20260102030405-00001", 1024).expect("创建日志写入器");
        log.write_bytes(b"hello\n").expect("写入日志");
        log.flush_bytes().expect("刷新日志");

        let path = dir.join("p-20260102030405-00001.01.log");
        let mut content = String::new();
        File::open(&path).expect("打开日志").read_to_string(&mut content).expect("读取日志");
        assert_eq!(content, "hello\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_happens_at_limit_and_wraps_after_twenty() {
        let dir = temp_dir("rotate");
        // 上限设成 4 字节：每条 4 字节正好写满一个文件，下一条就滚动。
        let log = SizeRollingWriter::new(&dir, "p", 4).expect("创建日志写入器");
        for _ in 0..20 {
            log.write_bytes(b"aaaa").expect("写入日志");
        }
        log.flush_bytes().expect("刷新日志");
        for index in FIRST_FILE_INDEX..=MAX_FILE_COUNT {
            let path = dir.join(file_name("p", index));
            assert!(path.exists(), "缺少序号文件 {}", path.display());
        }

        // 第 21 条应回卷覆盖 01。
        log.write_bytes(b"bbbb").expect("写入日志");
        log.flush_bytes().expect("刷新日志");
        let mut content = String::new();
        File::open(dir.join(file_name("p", FIRST_FILE_INDEX)))
            .expect("打开 01 号文件")
            .read_to_string(&mut content)
            .expect("读取 01 号文件");
        assert_eq!(content, "bbbb", "回卷后 01 号文件应被覆盖为新内容");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_directory_reports_error_instead_of_panicking() {
        let dir = temp_dir("blocked");
        fs::create_dir_all(&dir).expect("创建临时目录");
        // 用一个普通文件占住 `logs` 这个名字，create_dir_all 必然失败。
        let blocker = dir.join(LOG_DIR_NAME);
        File::create(&blocker).expect("创建占位文件");

        let result = SizeRollingWriter::new(&blocker, "p", 1024);
        assert!(result.is_err(), "目录不可用时必须返回错误而不是 panic");

        let _ = fs::remove_dir_all(&dir);
    }
}
