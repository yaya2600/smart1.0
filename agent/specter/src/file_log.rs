//! Specter 文件日志。
//!
//! 现场排障时 stdout 往往抓不到（载荷在后台拉起，没有控制台），所以每个
//! 进程都在 **exe 同级 `logs/`** 下留一份持久日志：
//!
//! * 命名：`<进程名>-YYYYMMDDHHMMSS-PPPPP.NN.log`
//!   - `YYYYMMDDHHMMSS` 为进程启动时的本地时间；
//!   - `PPPPP` 为 5 位十进制 PID；
//!   - `NN` 为 `01..=20` 的滚动序号。
//! * 单个文件写满 50 MB 后切到下一个序号；写满 `20` 后回卷覆盖 `01`
//!   （先进先出，最旧的日志先被覆盖，磁盘占用上界固定为 20 × 50 MB）。
//! * `logs/` 建不出来（只读介质、权限不足等）时由调用方降级为纯 stdout，
//!   本模块只返回错误，绝不 panic。
//!
//! 这里刻意不引入 `tracing-appender`：它只按时间滚动，不满足 50 MB 上限，
//! 而且会额外带一个后台线程与若干依赖；Agent 载荷对体积和线程数都敏感。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::fmt::MakeWriter;

/// 单个日志文件的大小上限：50 MB（与 AGENTS.md 日志规范一致）。
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// 保留的文件序号上限。写满 20 后回卷到 01，形成 20 个文件的 FIFO 环。
const MAX_FILE_COUNT: u8 = 20;

/// 文件序号从 01 开始（`00` 留给「未初始化」语义，不落盘）。
const FIRST_FILE_INDEX: u8 = 1;

/// 日志子目录名，固定放在 exe 同级。
const LOG_DIR_NAME: &str = "logs";

/// 文件名与序号之间的分隔符。
const FILE_SUFFIX_SEPARATOR: char = '.';

/// 文件后缀。
const FILE_EXTENSION: &str = "log";

/// 无法取到 exe 名称时使用的兜底进程名。
const FALLBACK_PROCESS_NAME: &str = "specter";

/// 进程级日志写入器：所有线程共享一个文件句柄，靠互斥量串行化。
///
/// 写入是同步的（没有后台线程）：Agent 载荷的日志量很小，换来的是进程被
/// 杀时最后几行一定已经落盘。
pub struct FileLog {
    /// 日志目录（`.../logs`），供启动日志打印位置。
    dir: PathBuf,
    /// 当前文件与写入进度，互斥保护。
    inner: Mutex<Inner>,
}

/// 当前文件句柄与写入进度。
struct Inner {
    /// 日志目录副本，滚动换文件时使用（避免每次回头借用 `FileLog`）。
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

impl FileLog {
    /// 按生产策略（exe 同级 `logs/`、50 MB、20 个文件）创建写入器。
    pub fn from_current_exe() -> io::Result<Self> {
        let dir = default_log_dir()?;
        let prefix = process_prefix();
        Self::with_limit(dir, prefix, MAX_FILE_BYTES)
    }

    /// 日志目录，供启动日志打印，方便现场找文件。
    pub fn directory(&self) -> &Path {
        &self.dir
    }

    /// 指定目录、前缀与单文件上限创建写入器（测试与生产共用同一条路径）。
    ///
    /// 目录不存在时会逐级创建；创建失败或首个文件打不开都会返回错误，
    /// 由调用方决定是否降级，不在这里 panic。
    fn with_limit(dir: PathBuf, prefix: String, limit: u64) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let file = open_log_file(&dir, &prefix, FIRST_FILE_INDEX)?;
        Ok(Self {
            dir: dir.clone(),
            inner: Mutex::new(Inner {
                dir,
                prefix,
                index: FIRST_FILE_INDEX,
                written: 0,
                limit,
                file,
            }),
        })
    }

    /// 追加一段字节，必要时先滚动文件。
    ///
    /// 锁中毒时继续用内部数据：日志写不进去比 panic 掉整个载荷更可接受。
    fn append(&self, buf: &[u8]) -> io::Result<usize> {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        inner.ensure_room(buf.len() as u64)?;
        inner.file.write_all(buf)?;
        inner.written = inner.written.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    /// 把缓冲区刷到磁盘。
    fn flush_file(&self) -> io::Result<()> {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        inner.file.flush()
    }
}

impl Inner {
    /// 确认当前文件还能容纳 `incoming` 字节；放不下就先滚动。
    ///
    /// `written == 0` 时即使单条记录超限也照写，避免「一条巨长日志把
    /// 滚动逻辑打成死循环」。判断用 `saturating_add`，防止极端值溢出。
    fn ensure_room(&mut self, incoming: u64) -> io::Result<()> {
        if self.written == 0 || self.written.saturating_add(incoming) <= self.limit {
            return Ok(());
        }
        self.rotate()
    }

    /// 切到下一个序号文件；`20` 之后回卷到 `01` 并截断旧内容。
    fn rotate(&mut self) -> io::Result<()> {
        let next = if self.index >= MAX_FILE_COUNT { FIRST_FILE_INDEX } else { self.index + 1 };
        let file = open_log_file(&self.dir, &self.prefix, next)?;
        self.index = next;
        self.file = file;
        self.written = 0;
        Ok(())
    }
}

/// `tracing` 的 `MakeWriter` 桥接：每条日志都借用同一个 `FileLog`。
impl<'a> MakeWriter<'a> for FileLog {
    type Writer = &'a FileLog;

    fn make_writer(&'a self) -> Self::Writer {
        self
    }
}

/// 让 `&FileLog` 满足 `io::Write`，这样 `fmt` layer 可以逐行写入。
impl Write for &FileLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        FileLog::append(self, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        FileLog::flush_file(self)
    }
}

/// 计算默认日志目录：exe 所在目录下的 `logs/`。
///
/// exe 路径取不到时退到当前工作目录，仍然失败才报错。
fn default_log_dir() -> io::Result<PathBuf> {
    let base = match std::env::current_exe() {
        Ok(exe) => exe
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("exe 路径没有父目录"))?,
        Err(_) => std::env::current_dir()?,
    };
    Ok(base.join(LOG_DIR_NAME))
}

/// 拼出本次进程的日志文件名前缀：`<进程名>-<YYYYMMDDHHMMSS>-<PPPPP>`。
fn process_prefix() -> String {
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

/// 拼出某个序号对应的完整文件路径：`<prefix>.NN.log`。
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
            .join(format!("specter-file-log-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn prefix_and_file_name_follow_policy() {
        let prefix = compose_prefix("specter", "20260102030405", 4321);
        assert_eq!(prefix, "specter-20260102030405-04321");
        assert_eq!(file_name(&prefix, 1), "specter-20260102030405-04321.01.log");
        assert_eq!(file_name(&prefix, 20), "specter-20260102030405-04321.20.log");
    }

    #[test]
    fn timestamp_is_14_digits() {
        let ts = local_timestamp();
        assert_eq!(ts.len(), 14, "时间戳必须是 YYYYMMDDHHMMSS：{ts}");
        assert!(ts.chars().all(|c| c.is_ascii_digit()), "时间戳含非数字：{ts}");
    }

    #[test]
    fn sanitize_component_replaces_illegal_chars() {
        assert_eq!(sanitize_component("spec:ter v2"), "spec_ter_v2");
        assert_eq!(sanitize_component(""), FALLBACK_PROCESS_NAME);
    }

    #[test]
    fn write_lands_in_first_file() {
        let dir = temp_dir("write");
        let log = FileLog::with_limit(dir.clone(), "specter-20260102030405-00001".into(), 1024)
            .expect("创建日志写入器");
        (&log).write_all(b"hello\n").expect("写入日志");
        (&log).flush().expect("刷新日志");

        let path = dir.join("specter-20260102030405-00001.01.log");
        let mut content = String::new();
        File::open(&path).expect("打开日志").read_to_string(&mut content).expect("读取日志");
        assert_eq!(content, "hello\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_happens_at_limit_and_wraps_after_twenty() {
        let dir = temp_dir("rotate");
        // 上限设成 4 字节：每条 4 字节正好写满一个文件，下一条就滚动。
        let log = FileLog::with_limit(dir.clone(), "p".into(), 4).expect("创建日志写入器");

        for _ in 0..20 {
            (&log).write_all(b"aaaa").expect("写入日志");
        }
        (&log).flush().expect("刷新日志");

        // 20 条 × 4 字节 = 正好填满 01..=20 各一次。
        for index in FIRST_FILE_INDEX..=MAX_FILE_COUNT {
            let path = dir.join(file_name("p", index));
            assert!(path.exists(), "缺少序号文件 {}", path.display());
        }

        // 第 21 条应回卷覆盖 01，序号回到 FIRST_FILE_INDEX。
        (&log).write_all(b"bbbb").expect("写入日志");
        (&log).flush().expect("刷新日志");
        let first = dir.join(file_name("p", FIRST_FILE_INDEX));
        let mut content = String::new();
        File::open(&first)
            .expect("打开 01 号文件")
            .read_to_string(&mut content)
            .expect("读取 01 号文件");
        assert_eq!(content, "bbbb", "回卷后 01 号文件应被覆盖为新内容");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unused_indexes_are_not_created() {
        let dir = temp_dir("unused");
        let log = FileLog::with_limit(dir.clone(), "p".into(), 1024).expect("创建日志写入器");
        (&log).write_all(b"x").expect("写入日志");
        (&log).flush().expect("刷新日志");

        assert!(dir.join(file_name("p", 1)).exists());
        assert!(!dir.join(file_name("p", 2)).exists(), "未触发滚动不应建 02");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_directory_reports_error_instead_of_panicking() {
        let dir = temp_dir("blocked");
        fs::create_dir_all(&dir).expect("创建临时目录");
        // 用一个普通文件占住 `logs` 这个名字，create_dir_all 必然失败。
        let blocker = dir.join(LOG_DIR_NAME);
        File::create(&blocker).expect("创建占位文件");

        let result = FileLog::with_limit(blocker.clone(), "p".into(), 1024);
        assert!(result.is_err(), "目录不可用时必须返回错误而不是 panic");

        let _ = fs::remove_dir_all(&dir);
    }
}
