//! 用户自己的远程目标（SSH / RDP）：14 个工具，两档粒度。
//!
//! - 一次性执行：`remote_list` / `remote_ssh_exec` / `remote_session_list`；
//! - SSH 会话级操作：目标增删（`remote_target_upsert` / `remote_target_delete`）、
//!   PTY 开读写改关（`remote_ssh_open` / `remote_ssh_read` /
//!   `remote_ssh_write` / `remote_ssh_resize` / `remote_ssh_close`）、
//!   任意会话关闭（`remote_session_close`）。
//! - RDP 图形桌面：开会话 / 取帧 / 键鼠输入
//!   （`remote_rdp_open` / `remote_rdp_frame` / `remote_rdp_input`），
//!   实现留在 `tools/remote_rdp.rs`，本文件不重复定义。
//!
//! 工具层只做「参数归一化 + 结果裁剪」，真正的业务在 app 派发层
//! （`dispatch/remote.rs`）。这样 GUI 命令与 AI 工具走同一段代码：目标是
//! 用户自己的机器，AI 与坐在键盘前的人权限完全相同，没有确认、审批、
//! 接管锁之类的闸门。
//!
//! 返回结构里的 `stdout` / `stderr` / PTY 增量文本按 `result_page_bytes`
//! 截断：SSH 一条 `cat` 或常驻 PTY 可能吐出几十 MB，原样塞进模型上下文
//! 既浪费预算也会顶掉历史消息。

use serde_json::{Value, json};

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::runtime::{CoreCommand, CoreDispatch};

/// 参数名：远程目标主键。
pub(super) const ARG_TARGET_ID: &str = "targetId";
/// 参数名：要在远端执行的命令原文。
const ARG_COMMAND: &str = "command";
/// 参数名：本次 SSH 执行的超时秒数。
const ARG_TIMEOUT_SECS: &str = "timeoutSecs";

/// SSH 执行允许的最短超时（秒）；0 会让连接刚建立就被取消。
const MIN_TIMEOUT_SECS: u64 = 1;
/// SSH 执行允许的最长超时（秒）；更长的交互需求应该用持久 PTY 会话。
const MAX_TIMEOUT_SECS: u64 = 300;
/// 未指定超时时的默认值（秒），与 GUI 命令层口径一致。
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// 会话命令名：列出已保存的远程目标。
const COMMAND_LIST_TARGETS: &str = "remote.list_targets";
/// 会话命令名：在 SSH 目标上执行一条命令。
const COMMAND_SSH_EXEC: &str = "remote.ssh_exec";
/// 会话命令名：列出进程内的远程会话快照。
const COMMAND_SESSION_LIST: &str = "remote.session_list";

/// 返回字段名：远端退出码。
const FIELD_EXIT_STATUS: &str = "exitStatus";
/// 返回字段名：标准输出。
const FIELD_STDOUT: &str = "stdout";
/// 返回字段名：标准错误。
const FIELD_STDERR: &str = "stderr";
/// 返回字段名：从建连到收尾的墙钟耗时（毫秒）。
const FIELD_DURATION_MS: &str = "durationMs";
/// 返回字段名：本次结果是否发生过截断（stdout 或 stderr 之一）。
const FIELD_TRUNCATED: &str = "truncated";
/// 返回字段名：stdout 截断前的真实字节数。
const FIELD_STDOUT_BYTES: &str = "stdoutBytes";
/// 返回字段名：stderr 截断前的真实字节数。
const FIELD_STDERR_BYTES: &str = "stderrBytes";

/// 目标 ID 的下界：主键从 1 开始，0 不是合法目标。
const MIN_TARGET_ID: u64 = 1;
/// 目标 ID 的上界：数据库主键是 i64，`optional_u64` 只接受非负数。
const MAX_TARGET_ID: u64 = i64::MAX as u64;

/// 派发层「目标 / 会话不存在」的稳定错误码。
///
/// 删除与关闭都是幂等动作，工具层据此把 `NOT_FOUND` 转成 `removed:false` /
/// `closed:false` 的成功结果，而不是让模型以为操作失败。
const CODE_NOT_FOUND: &str = "NOT_FOUND";

// ---------------------------------------------------------------------------
// 会话级工具：目标增删、PTY 开读写改关、任意会话关闭。
//
// 与上面的三个一次性工具一样，这里只做参数归一化与结果裁剪；真正的
// 连接、保险箱、会话表都在 app 派发层，GUI 与 AI 共用同一段实现。
// ---------------------------------------------------------------------------

/// 参数名：远程目标主键；新增时省略，更新时必填。
pub(super) const ARG_ID: &str = "id";
/// 参数名：协议，取值 `ssh` 或 `rdp`。
const ARG_PROTOCOL: &str = "protocol";
/// 参数名：目标主机（域名或 IP 原文）。
pub(super) const ARG_HOST: &str = "host";
/// 参数名：目标端口。
pub(super) const ARG_PORT: &str = "port";
/// 参数名：登录用户名。
pub(super) const ARG_USERNAME: &str = "username";
/// 参数名：目标显示标题；省略时由派发层回落到 `username@host`。
const ARG_TITLE: &str = "title";
/// 参数名：明文口令；只向下传给派发层，工具层不落日志、不回显。
pub(super) const ARG_PASSWORD: &str = "password";
/// 参数名：凭据保险箱里的引用；与 `password` 二选一，同时给出时口令优先。
pub(super) const ARG_CREDENTIAL_REF: &str = "credentialRef";
/// 参数名：远程会话号。
pub(super) const ARG_SESSION_ID: &str = "sessionId";
/// 参数名：写入 PTY 的原始数据。
const ARG_DATA: &str = "data";
/// 参数名：写入后是否补一个换行符。
const ARG_NEWLINE: &str = "newline";
/// 参数名：终端列数。
const ARG_COLS: &str = "cols";
/// 参数名：终端行数。
const ARG_ROWS: &str = "rows";
/// 参数名：读取增量时的绝对字节游标。
const ARG_CURSOR: &str = "cursor";
/// 参数名：游标别名；兼容按 `sinceOffset` 命名的调用方，`cursor` 优先。
const ARG_SINCE_OFFSET: &str = "sinceOffset";
/// 参数名：单次读取的字节上限。
const ARG_MAX_BYTES: &str = "maxBytes";

/// 协议取值：SSH。
const PROTOCOL_SSH: &str = "ssh";
/// 协议取值：RDP。
const PROTOCOL_RDP: &str = "rdp";

/// 会话命令名：新增或更新远程目标。
const COMMAND_TARGET_UPSERT: &str = "remote.target_upsert";
/// 会话命令名：删除远程目标。
const COMMAND_TARGET_DELETE: &str = "remote.target_delete";
/// 会话命令名：开启 SSH 交互式 PTY 会话。
const COMMAND_SSH_OPEN: &str = "remote.ssh_open";
/// 会话命令名：从 PTY 输出缓冲读增量。
const COMMAND_SSH_READ: &str = "remote.ssh_read";
/// 会话命令名：向 PTY 写入数据。
const COMMAND_SSH_WRITE: &str = "remote.ssh_write";
/// 会话命令名：调整 PTY 窗口尺寸。
const COMMAND_SSH_RESIZE: &str = "remote.ssh_resize";
/// 会话命令名：关闭 SSH PTY 会话。
const COMMAND_SSH_CLOSE: &str = "remote.ssh_close";
/// 会话命令名：关闭任意协议的远程会话。
const COMMAND_SESSION_CLOSE: &str = "remote.session_close";

/// 返回字段名：会话所属协议（`ssh` / `rdp`）。
const FIELD_PROTOCOL: &str = "protocol";
/// 返回字段名：远程会话号。
pub(super) const FIELD_SESSION_ID: &str = "sessionId";
/// 返回字段名：读取到的增量文本。
const FIELD_TEXT: &str = "text";
/// 返回字段名：下一次读取应使用的绝对字节游标。
const FIELD_CURSOR: &str = "cursor";
/// 返回字段名：本次实际返回的字节数。
///
/// 读：已截断文本的 UTF-8 字节数；写：真正落进终端的字节数（不含自动补的换行）。
/// 两处口径必须一致，否则模型无法用同一个字段判断有没有被截断。
const FIELD_BYTES: &str = "bytes";
/// 返回字段名：服务端原始总大小；派发层拿不到时显式给 null，不留缺字段。
const FIELD_TOTAL_BYTES: &str = "totalBytes";
/// 返回字段名：读取到的增量文本（与 `text` 同值，新旧调用方都能取到）。
const FIELD_CONTENT: &str = "content";
/// 返回字段名：本次写入是否自动补了换行。
const FIELD_APPENDED_NEWLINE: &str = "appendedNewline";
/// 返回字段名：删除是否真的删掉了一行（false 表示目标本来就不存在）。
const FIELD_REMOVED: &str = "removed";
/// 返回字段名：关闭是否真的关掉了一条会话（false 表示会话本来就不存在）。
const FIELD_CLOSED: &str = "closed";
/// 返回字段名：结果来源标记。
const FIELD_SOURCE: &str = "source";
/// 来源标记取值：按已保存目标（targetId）执行。
pub(super) const SOURCE_TARGET: &str = "target";
/// 来源标记取值：内联连接，或没有 targetId 的会话级操作。
pub(super) const SOURCE_ADHOC: &str = "adhoc";

/// 协议默认端口：SSH，与 IANA 分配一致。
const DEFAULT_SSH_PORT: u64 = 22;
/// 协议默认端口：RDP，与 IANA 分配一致。
const DEFAULT_RDP_PORT: u64 = 3389;
/// 端口下界：0 不是可连接端口。
pub(super) const MIN_PORT: u64 = 1;
/// 端口上界：TCP 端口是 16 位无符号数。
pub(super) const MAX_PORT: u64 = 65535;
/// PTY 列数下界：0 列会被多数 sshd 拒绝（与 `ssh_pty.rs` 一致）。
const MIN_PTY_COLS: u64 = 1;
/// PTY 列数上界：正常终端不会超过四位数（与 `ssh_pty.rs` 一致）。
const MAX_PTY_COLS: u64 = 1000;
/// PTY 默认列数：与 GUI 命令层一致。
const DEFAULT_PTY_COLS: u64 = 120;
/// PTY 行数下界：0 行会被多数 sshd 拒绝（与 `ssh_pty.rs` 一致）。
const MIN_PTY_ROWS: u64 = 1;
/// PTY 行数上界：正常终端不会超过四位数（与 `ssh_pty.rs` 一致）。
const MAX_PTY_ROWS: u64 = 1000;
/// PTY 默认行数：与 GUI 命令层一致。
const DEFAULT_PTY_ROWS: u64 = 32;
/// 单次读取最小字节数：0 字节没有意义。
const MIN_READ_BYTES: u64 = 1;
/// 单次读取硬上限：与 PTY 输出保留窗口 1 MiB 对齐。
const MAX_READ_BYTES: u64 = 1024 * 1024;
/// 未指定游标时的默认起点：会话字节流开头。
const DEFAULT_READ_CURSOR: u64 = 0;
/// 会话号下界：`RemoteManager` 从 1 开始分配。
const MIN_SESSION_ID: u64 = 1;
/// 会话号上界：会话表使用 u64 主键。
const MAX_SESSION_ID: u64 = u64::MAX;

/// 列出全部远程目标；`hasCredential` 由派发层探测保险箱得出。
///
/// 结果统一带 `source: "target"`：这里列的就是目标簿本身。
pub async fn run_list(core: &dyn CoreDispatch) -> Result<ToolOutcome, ToolError> {
    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_LIST_TARGETS.to_owned(),
            params: json!({}),
        })
        .await?;
    Ok(ToolOutcome::text(with_source(data, SOURCE_TARGET, &[])))
}

/// 列出进程内已打开的远程会话（只读内存表，不触发连接）。
///
/// 会话快照里没有 `targetId`，无法反推是目标开会话还是内联连接，
/// 因此统一标 `source: "adhoc"`（「不来自目标簿」的唯一诚实取值）。
pub async fn run_session_list(core: &dyn CoreDispatch) -> Result<ToolOutcome, ToolError> {
    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SESSION_LIST.to_owned(),
            params: json!({}),
        })
        .await?;
    Ok(ToolOutcome::text(with_source(data, SOURCE_ADHOC, &[])))
}

/// 在指定 SSH 目标上执行一条命令，等它跑完再返回。
///
/// `result_page_bytes` 是本次 run 的结果分页预算，`stdout` / `stderr`
/// 各自按它截断；`stdoutBytes` / `stderrBytes` 始终是截断前的真实字节数，
/// 模型据此判断是否需要改用 `workspace_shell` 之类的方式取全量。
pub async fn run_ssh_exec(
    core: &dyn CoreDispatch,
    args: &Value,
    result_page_bytes: usize,
) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    // 目标 id 接受 `targetId` 或兼容别名 `id`，两种历史写法都不该断。
    let target_id = required_target_id(args)?;
    // 命令保留首尾空白：`echo "  x  "` 这类语义不能因为工具层 trim 而改变。
    let command = reader.required_raw_str(ARG_COMMAND)?;
    if command.trim().is_empty() {
        return Err(ToolError::invalid(format!("参数 `{ARG_COMMAND}` 不能为空")));
    }
    let timeout_secs = reader
        .optional_u64(ARG_TIMEOUT_SECS, MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TIMEOUT_SECS);

    // 用 Map 显式构造，保证下发的键就是模型看到的 camelCase 名称。
    let mut params = serde_json::Map::new();
    params.insert(ARG_TARGET_ID.to_owned(), json!(target_id));
    params.insert(ARG_COMMAND.to_owned(), json!(command));
    params.insert(ARG_TIMEOUT_SECS.to_owned(), json!(timeout_secs));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_EXEC.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    let stdout_raw = data.get(FIELD_STDOUT).and_then(Value::as_str).unwrap_or_default();
    let stderr_raw = data.get(FIELD_STDERR).and_then(Value::as_str).unwrap_or_default();
    // 传输层会先按 4 MiB 单路上限截断；它报的字节数才是真实到达量，
    // 拿字符串长度当总数会少报，模型就无法判断是否该换分页/落盘方式。
    let stdout_bytes = data
        .get(FIELD_STDOUT_BYTES)
        .and_then(Value::as_u64)
        .map_or(stdout_raw.len(), |value| usize::try_from(value).unwrap_or(usize::MAX));
    let stderr_bytes = data
        .get(FIELD_STDERR_BYTES)
        .and_then(Value::as_u64)
        .map_or(stderr_raw.len(), |value| usize::try_from(value).unwrap_or(usize::MAX));
    let transport_truncated = data.get(FIELD_TRUNCATED).and_then(Value::as_bool).unwrap_or(false);
    let (stdout, stdout_cut) = super::workspace::truncate_bytes(stdout_raw, result_page_bytes);
    let (stderr, stderr_cut) = super::workspace::truncate_bytes(stderr_raw, result_page_bytes);

    let mut out = serde_json::Map::new();
    out.insert(
        FIELD_EXIT_STATUS.to_owned(),
        data.get(FIELD_EXIT_STATUS).cloned().unwrap_or(Value::Null),
    );
    out.insert(FIELD_STDOUT.to_owned(), Value::String(stdout));
    out.insert(FIELD_STDERR.to_owned(), Value::String(stderr));
    out.insert(
        FIELD_DURATION_MS.to_owned(),
        data.get(FIELD_DURATION_MS).cloned().unwrap_or(Value::Null),
    );
    out.insert(
        FIELD_TRUNCATED.to_owned(),
        Value::Bool(transport_truncated || stdout_cut || stderr_cut),
    );
    out.insert(FIELD_STDOUT_BYTES.to_owned(), json!(stdout_bytes));
    out.insert(FIELD_STDERR_BYTES.to_owned(), json!(stderr_bytes));

    // 这条命令是按已保存目标执行的，来源固定是 target。
    Ok(ToolOutcome::text(with_source(Value::Object(out), SOURCE_TARGET, &[])))
}

/// 读取可选字符串但不 trim：口令首尾空格可能是语义的一部分。
pub(super) fn optional_raw_string(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是字符串"))),
    }
}

/// 读取可选的目标主键，同时接受 `targetId` 与兼容别名 `id`。
///
/// 两个名字指向同一字段：只给一个就用它；同时给出且值不同时拒绝，
/// 而不是悄悄挑一个执行——那会让模型以为改的是另一个目标。
pub(super) fn optional_target_id(args: &Value) -> Result<Option<u64>, ToolError> {
    let reader = Args::new(args);
    let by_target_id = reader.optional_u64(ARG_TARGET_ID, MIN_TARGET_ID, MAX_TARGET_ID)?;
    let by_alias = reader.optional_u64(ARG_ID, MIN_TARGET_ID, MAX_TARGET_ID)?;
    match (by_target_id, by_alias) {
        (Some(left), Some(right)) if left != right => Err(ToolError::invalid(format!(
            "参数 `{ARG_TARGET_ID}` 与兼容别名 `{ARG_ID}` 同时给出但值不同（{left} 与 {right}）；它们是同一字段，请只保留一个"
        ))),
        (Some(value), _) | (None, Some(value)) => Ok(Some(value)),
        (None, None) => Ok(None),
    }
}

/// 读取必填的目标主键；0 与负数一律拒绝。
pub(super) fn required_target_id(args: &Value) -> Result<u64, ToolError> {
    optional_target_id(args)?.ok_or_else(|| {
        ToolError::invalid(format!("缺少必填参数 `{ARG_TARGET_ID}`（兼容别名 `{ARG_ID}`）"))
    })
}

/// 读取必填的会话号。
pub(super) fn required_session_id(args: &Value) -> Result<u64, ToolError> {
    Args::new(args)
        .optional_u64(ARG_SESSION_ID, MIN_SESSION_ID, MAX_SESSION_ID)?
        .ok_or_else(|| ToolError::invalid(format!("缺少必填参数 `{ARG_SESSION_ID}`")))
}

/// 把派发层返回的对象补上 `source`（`target` / `adhoc`），并覆盖指定字段。
///
/// 非对象返回值（例如纯字符串）包进 `result`，保证来源标记永远在顶层，模型与审计侧不必为不同工具写不同解析分支。
pub(super) fn with_source(data: Value, source: &str, fields: &[(&str, Value)]) -> Value {
    let mut map = match data {
        Value::Object(map) => map,
        other => {
            let mut map = serde_json::Map::new();
            map.insert("result".to_owned(), other);
            map
        }
    };
    for (key, value) in fields {
        map.insert((*key).to_owned(), value.clone());
    }
    map.insert(FIELD_SOURCE.to_owned(), Value::String(source.to_owned()));
    Value::Object(map)
}

/// 新增或更新一个远程目标（SSH / RDP），返回目标 id。
///
/// 口令走 `password` 时由派发层转存保险箱，工具层不保留、不写日志；
/// `password` 与 `credentialRef` 同时给出时口令优先。
pub async fn run_target_upsert(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    // 更新用的主键同样接受 `targetId` 别名；下发给派发层时仍用 `id`（它只认这个键）。
    let id = optional_target_id(args)?;
    let protocol = reader.required_str(ARG_PROTOCOL)?.to_ascii_lowercase();
    if protocol != PROTOCOL_SSH && protocol != PROTOCOL_RDP {
        return Err(ToolError::invalid(format!(
            "参数 `{ARG_PROTOCOL}` 只接受 `{PROTOCOL_SSH}` 或 `{PROTOCOL_RDP}`，收到 `{protocol}`"
        )));
    }
    let host = reader.required_str(ARG_HOST)?;
    let username = reader.required_str(ARG_USERNAME)?;
    let default_port = if protocol == PROTOCOL_SSH { DEFAULT_SSH_PORT } else { DEFAULT_RDP_PORT };
    let port = reader.optional_u64(ARG_PORT, MIN_PORT, MAX_PORT)?.unwrap_or(default_port);
    let title = reader.optional_str(ARG_TITLE)?.unwrap_or_default();
    let password = optional_raw_string(args, ARG_PASSWORD)?;
    let credential_ref = reader.optional_str(ARG_CREDENTIAL_REF)?;

    let mut params = serde_json::Map::new();
    if let Some(id) = id {
        params.insert(ARG_ID.to_owned(), json!(id));
    }
    params.insert(ARG_PROTOCOL.to_owned(), json!(protocol));
    params.insert(ARG_HOST.to_owned(), json!(host));
    params.insert(ARG_PORT.to_owned(), json!(port));
    params.insert(ARG_USERNAME.to_owned(), json!(username));
    params.insert(ARG_TITLE.to_owned(), json!(title));
    if let Some(secret) = password {
        params.insert(ARG_PASSWORD.to_owned(), json!(secret));
    }
    if let Some(reference) = credential_ref {
        params.insert(ARG_CREDENTIAL_REF.to_owned(), json!(reference));
    }

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_TARGET_UPSERT.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    let saved_id = data.get(ARG_ID).cloned().unwrap_or(Value::Null);
    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_TARGET_UPSERT,
        target_id = %saved_id,
        protocol = %protocol,
        "保存远程目标"
    );
    Ok(ToolOutcome::text(with_source(data, SOURCE_TARGET, &[])))
}

/// 删除一个远程目标，返回 `targetId` + `removed`。
///
/// 只删目标簿里的一行：**不动**已打开的会话，也不清凭据保险箱里的口令
/// （已开会话用内存里的凭据跑完，口令留给用户在凭据页自己清理）。
/// 目标不存在时按幂等成功返回 `removed: false`——重复删除不该报错。
pub async fn run_target_delete(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let target_id = required_target_id(args)?;

    let mut params = serde_json::Map::new();
    params.insert(ARG_TARGET_ID.to_owned(), json!(target_id));

    let removed = match core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_TARGET_DELETE.to_owned(),
            params: Value::Object(params),
        })
        .await
    {
        Ok(_) => true,
        // 派发层对缺行先判 NOT_FOUND；删除本身幂等，工具层把它兜成 removed:false。
        // 为什么不改派发层：GUI 与 AI 共用那段代码，改它会连带改变 GUI 的报错口径。
        Err(error) if error.code == CODE_NOT_FOUND => false,
        Err(error) => return Err(error),
    };

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_TARGET_DELETE,
        target_id,
        removed,
        "删除远程目标"
    );
    let mut out = serde_json::Map::new();
    out.insert(ARG_TARGET_ID.to_owned(), json!(target_id));
    out.insert(FIELD_REMOVED.to_owned(), json!(removed));
    Ok(ToolOutcome::text(with_source(Value::Object(out), SOURCE_TARGET, &[])))
}

/// 打开一条交互式 SSH PTY 会话，返回 `sessionId`。
///
/// 两种入参二选一：`targetId`（兼容别名 `id`）复用已保存的目标；或内联
/// `host` + `port` + `username` + `password`/`credentialRef`。
/// `targetId` 与内联字段同时给出时一并下发，由派发层决定优先级；
/// 结果 `source` 按是否给了 `targetId` 标 `target` / `adhoc`。
pub async fn run_ssh_open(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    // 主键接受 `targetId` 或兼容别名 `id`；两种历史写法都要能开会话。
    let target_id = optional_target_id(args)?;
    let host = reader.optional_str(ARG_HOST)?;
    let port = reader.optional_u64(ARG_PORT, MIN_PORT, MAX_PORT)?;
    let username = reader.optional_str(ARG_USERNAME)?;
    let cols =
        reader.optional_u64(ARG_COLS, MIN_PTY_COLS, MAX_PTY_COLS)?.unwrap_or(DEFAULT_PTY_COLS);
    let rows =
        reader.optional_u64(ARG_ROWS, MIN_PTY_ROWS, MAX_PTY_ROWS)?.unwrap_or(DEFAULT_PTY_ROWS);
    let password = optional_raw_string(args, ARG_PASSWORD)?;
    let credential_ref = reader.optional_str(ARG_CREDENTIAL_REF)?;

    // targetId 与内联连接二选一；都缺时把两种合法形态连同示例一起给出，
    // 让模型下一轮就能改对，而不是反复猜字段名。
    if target_id.is_none() {
        let usage = format!(
            "合法形态二选一：① 已保存目标 {{\"{ARG_TARGET_ID}\": 7}}（兼容别名 \"{ARG_ID}\"）；\
             ② 内联连接 {{\"{ARG_HOST}\": \"10.0.0.5\", \"{ARG_USERNAME}\": \"root\", \
             \"{ARG_PASSWORD}\": \"...\"}}（口令也可换成 \"{ARG_CREDENTIAL_REF}\" 引用保险箱）"
        );
        if host.is_none() {
            return Err(ToolError::invalid(format!(
                "缺少 `{ARG_TARGET_ID}`，也没有内联的 `{ARG_HOST}`。{usage}"
            )));
        }
        if username.is_none() {
            return Err(ToolError::invalid(format!("内联连接必须提供 `{ARG_USERNAME}`。{usage}")));
        }
        if password.is_none() && credential_ref.is_none() {
            return Err(ToolError::invalid(format!(
                "内联连接必须提供 `{ARG_PASSWORD}` 或 `{ARG_CREDENTIAL_REF}`。{usage}"
            )));
        }
    }

    let mut params = serde_json::Map::new();
    if let Some(id) = target_id {
        params.insert(ARG_TARGET_ID.to_owned(), json!(id));
    }
    if let Some(host) = host {
        params.insert(ARG_HOST.to_owned(), json!(host));
    }
    if let Some(port) = port {
        params.insert(ARG_PORT.to_owned(), json!(port));
    }
    if let Some(username) = username {
        params.insert(ARG_USERNAME.to_owned(), json!(username));
    }
    params.insert(ARG_COLS.to_owned(), json!(cols));
    params.insert(ARG_ROWS.to_owned(), json!(rows));
    if let Some(secret) = password {
        params.insert(ARG_PASSWORD.to_owned(), json!(secret));
    }
    if let Some(reference) = credential_ref {
        params.insert(ARG_CREDENTIAL_REF.to_owned(), json!(reference));
    }

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_OPEN.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    let session_id = data.get(FIELD_SESSION_ID).cloned().unwrap_or(Value::Null);
    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SSH_OPEN,
        session_id = %session_id,
        cols,
        rows,
        "打开 SSH PTY 会话"
    );
    // 无论派发层回对象还是裸数字，都把会话号固定放在顶层，模型只看一个键。
    // 用了 targetId（或别名 id）就是目标簿开会话，否则是内联连接。
    let source = if target_id.is_some() { SOURCE_TARGET } else { SOURCE_ADHOC };
    Ok(ToolOutcome::text(with_source(data, source, &[(FIELD_SESSION_ID, session_id)])))
}

/// 从 SSH PTY 的输出缓冲读取增量，返回文本与下一次读取的游标。
///
/// `cursor`（别名 `sinceOffset`）是绝对字节游标，省略时从 0 开始；
/// `maxBytes` 与本次 run 的结果分页预算取较小值，超出部分截断。
/// 返回 `content`（与 `text` 同值）、`bytes`（这次实际返回的字节数）、
/// `truncated`、`totalBytes`（派发层只回本次窗口，拿不到服务端总大小，固定 null）。
pub async fn run_ssh_read(
    core: &dyn CoreDispatch,
    args: &Value,
    result_page_bytes: usize,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let cursor = match reader.optional_u64(ARG_CURSOR, 0, u64::MAX)? {
        Some(value) => value,
        None => reader.optional_u64(ARG_SINCE_OFFSET, 0, u64::MAX)?.unwrap_or(DEFAULT_READ_CURSOR),
    };
    let max_bytes = reader.optional_u64(ARG_MAX_BYTES, MIN_READ_BYTES, MAX_READ_BYTES)?;
    let budget = match max_bytes {
        Some(limit) => limit.min(result_page_bytes as u64),
        None => result_page_bytes as u64,
    };
    // 预算为 0 时仍向下发 1 字节，避免派发层把 0 当成非法参数；截断仍按 0 执行。
    let dispatch_budget = budget.max(MIN_READ_BYTES);

    let mut params = serde_json::Map::new();
    params.insert(ARG_SESSION_ID.to_owned(), json!(session_id));
    params.insert(ARG_CURSOR.to_owned(), json!(cursor));
    params.insert(ARG_MAX_BYTES.to_owned(), json!(dispatch_budget));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_READ.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    let raw_text = data.get(FIELD_TEXT).and_then(Value::as_str).unwrap_or_default();
    let raw_bytes = raw_text.len();
    let (text, cut) = super::workspace::truncate_bytes(raw_text, budget as usize);
    let next_cursor = data.get(FIELD_CURSOR).and_then(Value::as_u64).unwrap_or(cursor);
    let dispatch_cut = data.get(FIELD_TRUNCATED).and_then(Value::as_bool).unwrap_or(false);
    let truncated = cut || dispatch_cut;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SSH_READ,
        session_id,
        bytes = raw_bytes,
        truncated,
        "读取 SSH PTY 增量"
    );
    // `bytes` 统一成「这次实际返回的字节数」（与 ssh_exec 口径一致），
    // 原始窗口长度只留在日志里；服务端总大小拿不到，`totalBytes` 显式给 null。
    let returned_bytes = text.len();
    let content = Value::String(text);
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[
            (FIELD_SESSION_ID, json!(session_id)),
            (FIELD_TEXT, content.clone()),
            (FIELD_CONTENT, content),
            (FIELD_CURSOR, json!(next_cursor)),
            (FIELD_TRUNCATED, json!(truncated)),
            (FIELD_BYTES, json!(returned_bytes)),
            (FIELD_TOTAL_BYTES, Value::Null),
        ],
    )))
}

/// 向 SSH PTY 写入原始数据；`newline` 为 true 时自动补一个换行符。
/// 返回 `bytes`（不含自动补的换行）与 `appendedNewline`（是否补了）。
pub async fn run_ssh_write(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let data_text = reader.required_raw_str(ARG_DATA)?;
    if data_text.is_empty() {
        return Err(ToolError::invalid(format!("参数 `{ARG_DATA}` 不能为空")));
    }
    let newline = reader.optional_bool(ARG_NEWLINE)?.unwrap_or(false);
    let mut payload = String::with_capacity(data_text.len() + if newline { 1 } else { 0 });
    payload.push_str(data_text);
    if newline {
        payload.push('\n');
    }
    // `bytes` 只算用户给的内容，不含工具层自动补的换行；补没补看 appendedNewline。
    let bytes = data_text.len();

    let mut params = serde_json::Map::new();
    params.insert(ARG_SESSION_ID.to_owned(), json!(session_id));
    params.insert(ARG_DATA.to_owned(), Value::String(payload));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_WRITE.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SSH_WRITE,
        session_id,
        bytes,
        "写入 SSH PTY"
    );
    Ok(ToolOutcome::text(with_source(
        data,
        SOURCE_ADHOC,
        &[
            (FIELD_SESSION_ID, json!(session_id)),
            (FIELD_BYTES, json!(bytes)),
            (FIELD_APPENDED_NEWLINE, json!(newline)),
        ],
    )))
}

/// 调整 SSH PTY 的窗口尺寸；列与行都必须显式给出。
pub async fn run_ssh_resize(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;
    let reader = Args::new(args);
    let cols = reader
        .optional_u64(ARG_COLS, MIN_PTY_COLS, MAX_PTY_COLS)?
        .ok_or_else(|| ToolError::invalid(format!("缺少必填参数 `{ARG_COLS}`")))?;
    let rows = reader
        .optional_u64(ARG_ROWS, MIN_PTY_ROWS, MAX_PTY_ROWS)?
        .ok_or_else(|| ToolError::invalid(format!("缺少必填参数 `{ARG_ROWS}`")))?;

    let mut params = serde_json::Map::new();
    params.insert(ARG_SESSION_ID.to_owned(), json!(session_id));
    params.insert(ARG_COLS.to_owned(), json!(cols));
    params.insert(ARG_ROWS.to_owned(), json!(rows));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_RESIZE.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SSH_RESIZE,
        session_id,
        cols,
        rows,
        "调整 SSH PTY 尺寸"
    );
    Ok(ToolOutcome::text(with_source(data, SOURCE_ADHOC, &[])))
}

/// 关闭 SSH PTY 会话；派发层本身幂等，结果固定 `closed: true`。
pub async fn run_ssh_close(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;

    let mut params = serde_json::Map::new();
    params.insert(ARG_SESSION_ID.to_owned(), json!(session_id));

    let data = core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SSH_CLOSE.to_owned(),
            params: Value::Object(params),
        })
        .await?;

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SSH_CLOSE,
        session_id,
        "关闭 SSH PTY 会话"
    );
    Ok(ToolOutcome::text(with_source(data, SOURCE_ADHOC, &[(FIELD_CLOSED, json!(true))])))
}

/// 关闭任意协议的远程会话。
///
/// SSH 会同时收掉 PTY 与内存会话表记录；RDP 分支由派发层交给连接表，
/// 失败时透传真实的 `RDP_*` 错误码（见 `core/src/remote/rdp/error.rs`），
/// 绝不 panic。会话不存在按幂等成功返回 `closed: false`。
pub async fn run_session_close(
    core: &dyn CoreDispatch,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let session_id = required_session_id(args)?;

    let mut params = serde_json::Map::new();
    params.insert(ARG_SESSION_ID.to_owned(), json!(session_id));

    // 关闭是幂等动作：会话本来就不在（NOT_FOUND）也算完成，只是 closed:false。
    // 与 remote_ssh_close 对齐，重复调用不该让模型以为失败。
    let data = match core
        .dispatch(CoreCommand::SessionCommand {
            command: COMMAND_SESSION_CLOSE.to_owned(),
            params: Value::Object(params),
        })
        .await
    {
        Ok(data) => Some(data),
        Err(error) if error.code == CODE_NOT_FOUND => None,
        Err(error) => return Err(error),
    };
    let closed = data.is_some();

    tracing::info!(
        target: crate::remote::REMOTE_LOG_TARGET,
        tool = super::TOOL_REMOTE_SESSION_CLOSE,
        session_id,
        closed,
        "关闭远程会话"
    );
    // 协议名失败时也给 null，保证同一工具的返回结构不随成败增删键。
    let protocol = data.as_ref().and_then(|value| value.get(FIELD_PROTOCOL).cloned());
    let fields = [
        (FIELD_SESSION_ID, json!(session_id)),
        (FIELD_CLOSED, json!(closed)),
        (FIELD_PROTOCOL, protocol.unwrap_or(Value::Null)),
    ];
    Ok(ToolOutcome::text(with_source(data.unwrap_or_else(|| json!({})), SOURCE_ADHOC, &fields)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::runtime::DispatchFuture;
    use super::*;

    /// 脚本化核心替身：固定回放一条应答（成功或失败）并记录收到的命令，不碰数据库、不发网络请求。
    struct ScriptedCore {
        /// 固定应答；`Err` 用于验证错误码原样透传。
        reply: Result<Value, ToolError>,
        /// 按调用顺序记录的命令。
        seen: Mutex<Vec<CoreCommand>>,
    }

    impl ScriptedCore {
        /// 构造一个固定应答的替身。
        fn new(reply: Result<Value, ToolError>) -> Self {
            Self { reply, seen: Mutex::new(Vec::new()) }
        }

        /// 取走已记录的命令，供断言使用。
        fn take_seen(&self) -> Vec<CoreCommand> {
            std::mem::take(&mut *self.seen.lock().expect("命令记录锁未中毒"))
        }
    }

    impl CoreDispatch for ScriptedCore {
        fn dispatch<'a>(
            &'a self,
            command: CoreCommand,
        ) -> DispatchFuture<'a, Result<Value, ToolError>> {
            self.seen.lock().expect("命令记录锁未中毒").push(command);
            let reply = self.reply.clone();
            Box::pin(async move { reply })
        }

        fn read_loot<'a>(
            &'a self,
            _loot_id: i64,
        ) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
            Box::pin(async { Err(ToolError::not_found("远程工具不读 loot")) })
        }
    }

    /// 14 个远程工具名都必须出现在 `definitions()` 里，否则模型根本看不到。
    #[test]
    fn definitions_cover_remote_tools() {
        let names: Vec<String> =
            super::super::definitions().into_iter().map(|tool| tool.name).collect();
        for expected in [
            super::super::TOOL_REMOTE_LIST,
            super::super::TOOL_REMOTE_SSH_EXEC,
            super::super::TOOL_REMOTE_SESSION_LIST,
            super::super::TOOL_REMOTE_TARGET_UPSERT,
            super::super::TOOL_REMOTE_TARGET_DELETE,
            super::super::TOOL_REMOTE_SSH_OPEN,
            super::super::TOOL_REMOTE_SSH_READ,
            super::super::TOOL_REMOTE_SSH_WRITE,
            super::super::TOOL_REMOTE_SSH_RESIZE,
            super::super::TOOL_REMOTE_SSH_CLOSE,
            super::super::TOOL_REMOTE_SESSION_CLOSE,
            super::super::TOOL_REMOTE_RDP_OPEN,
            super::super::TOOL_REMOTE_RDP_FRAME,
            super::super::TOOL_REMOTE_RDP_INPUT,
        ] {
            assert!(names.iter().any(|name| name == expected), "缺少工具定义 {expected}");
        }
    }

    /// 派发层报错时工具层原样透传错误码，不 panic、不改写成别的码。
    #[tokio::test]
    async fn list_targets_propagates_db_error() {
        let core = ScriptedCore::new(Err(ToolError::api("DB_ERROR", "列表不可用")));

        let error = run_list(&core).await.expect_err("数据库不可用");

        assert_eq!(error.code, "DB_ERROR");
        assert_eq!(
            core.take_seen(),
            vec![CoreCommand::SessionCommand {
                command: COMMAND_LIST_TARGETS.to_owned(),
                params: json!({}),
            }]
        );
    }

    /// 恰好等于预算不截断；多一个字节才截断，字节数按原始长度上报。
    #[tokio::test]
    async fn ssh_exec_truncates_only_past_budget() {
        let exact = "A".repeat(16);
        let core = ScriptedCore::new(Ok(json!({
            "exitStatus": 0,
            "stdout": exact,
            "stderr": "",
            "durationMs": 5,
        })));

        let outcome = run_ssh_exec(&core, &json!({ "targetId": 7, "command": "true" }), 16)
            .await
            .expect("执行成功");
        assert_eq!(outcome.structured["truncated"], false);
        assert_eq!(outcome.structured["stdout"], exact);
        assert_eq!(outcome.structured["stdoutBytes"], 16);

        let long = "B".repeat(17);
        let core = ScriptedCore::new(Ok(json!({
            "exitStatus": 0,
            "stdout": long,
            "stderr": "",
            "durationMs": 5,
        })));
        let outcome = run_ssh_exec(&core, &json!({ "targetId": 7, "command": "true" }), 16)
            .await
            .expect("执行成功");
        assert_eq!(outcome.structured["truncated"], true);
        assert_eq!(outcome.structured["stdout"], "B".repeat(16));
        assert_eq!(outcome.structured["stdoutBytes"], 17);
    }

    /// 多字节字符被切断时落在字符边界上，结果仍是合法 UTF-8。
    #[tokio::test]
    async fn ssh_exec_truncation_keeps_utf8_boundary() {
        // 4 个汉字共 12 字节；预算 7 字节只能留下前 2 个（6 字节）。
        let core = ScriptedCore::new(Ok(json!({
            "exitStatus": 0,
            "stdout": "中文中文",
            "stderr": "",
            "durationMs": 5,
        })));

        let outcome = run_ssh_exec(&core, &json!({ "targetId": 7, "command": "ls" }), 7)
            .await
            .expect("执行成功");
        let stdout = outcome.structured["stdout"].as_str().expect("字符串");
        assert_eq!(stdout, "中文");
        assert_eq!(outcome.structured["truncated"], true);
        assert_eq!(outcome.structured["stdoutBytes"], 12);
        assert!(std::str::from_utf8(stdout.as_bytes()).is_ok());
    }

    /// 下发的参数键统一 camelCase，且非法超时在派发前就被拒绝。
    #[tokio::test]
    async fn ssh_exec_sends_camel_case_params_and_rejects_bad_timeout() {
        let core = ScriptedCore::new(Ok(json!({
            "exitStatus": null,
            "stdout": "",
            "stderr": "",
            "durationMs": 1,
        })));

        run_ssh_exec(&core, &json!({ "targetId": 7, "command": "whoami" }), 64)
            .await
            .expect("执行成功");
        let seen = core.take_seen();
        match &seen[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_SSH_EXEC);
                assert_eq!(params["targetId"], 7);
                assert_eq!(params["command"], "whoami");
                assert_eq!(params["timeoutSecs"], DEFAULT_TIMEOUT_SECS);
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }

        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_ssh_exec(
            &core,
            &json!({ "targetId": 7, "command": "whoami", "timeoutSecs": 0 }),
            64,
        )
        .await
        .expect_err("超时越界");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 目标新增：省略端口按协议回落（SSH 22 / RDP 3389），非法协议在派发前拒绝。
    #[tokio::test]
    async fn target_upsert_defaults_port_and_rejects_bad_protocol() {
        let core = ScriptedCore::new(Ok(json!({ "id": 3, "protocol": "ssh" })));
        let outcome = run_target_upsert(
            &core,
            &json!({ "protocol": "SSH", "host": "10.0.0.5", "username": "root" }),
        )
        .await
        .expect("保存成功");
        assert_eq!(outcome.structured["source"], SOURCE_TARGET);
        let seen = core.take_seen();
        match &seen[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_TARGET_UPSERT);
                assert_eq!(params["protocol"], PROTOCOL_SSH);
                assert_eq!(params["port"], DEFAULT_SSH_PORT);
                // 口令没给就不该凭空下发。
                assert!(params.get(ARG_PASSWORD).is_none());
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }

        let core = ScriptedCore::new(Ok(json!({})));
        run_target_upsert(
            &core,
            &json!({ "protocol": "rdp", "host": "10.0.0.6", "username": "admin" }),
        )
        .await
        .expect("保存成功");
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { params, .. } => {
                assert_eq!(params["port"], DEFAULT_RDP_PORT);
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }

        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_target_upsert(
            &core,
            &json!({ "protocol": "ftp", "host": "10.0.0.7", "username": "u" }),
        )
        .await
        .expect_err("非法协议");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 删除目标走同一条命令；缺 targetId 直接拒绝。
    #[tokio::test]
    async fn target_delete_requires_target_id() {
        let core = ScriptedCore::new(Ok(json!({ "deleted": true })));
        let outcome = run_target_delete(&core, &json!({ "targetId": 9 })).await.expect("删除成功");
        assert_eq!(outcome.structured["removed"], true);
        assert_eq!(outcome.structured["source"], SOURCE_TARGET);
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_TARGET_DELETE);
                assert_eq!(params["targetId"], 9);
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }

        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_target_delete(&core, &json!({})).await.expect_err("缺少目标 id");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 内联连接缺凭据时在工具层就拒绝，不把半截参数发给派发层。
    #[tokio::test]
    async fn ssh_open_inline_requires_credential() {
        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_ssh_open(&core, &json!({ "host": "10.0.0.5", "username": "root" }))
            .await
            .expect_err("缺凭据");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 用 targetId 开会话时下发默认 120×32；内联口令保留原样。
    #[tokio::test]
    async fn ssh_open_sends_target_and_default_pty_size() {
        let core = ScriptedCore::new(Ok(json!({ "sessionId": 4 })));
        let outcome = run_ssh_open(&core, &json!({ "targetId": 7, "password": " s3cret " }))
            .await
            .expect("打开成功");
        assert_eq!(outcome.structured["source"], SOURCE_TARGET);
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_SSH_OPEN);
                assert_eq!(params["targetId"], 7);
                assert_eq!(params["cols"], DEFAULT_PTY_COLS);
                assert_eq!(params["rows"], DEFAULT_PTY_ROWS);
                // 口令保留首尾空白：改动它会让登录失败。
                assert_eq!(params["password"], " s3cret ");
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }
    }

    /// 读增量：按预算截断到字符边界，bytes 报实际返回长度，cursor 原样回传。
    #[tokio::test]
    async fn ssh_read_truncates_and_reports_bytes() {
        let core = ScriptedCore::new(Ok(json!({ "text": "中文中文", "cursor": 12 })));
        let outcome = run_ssh_read(&core, &json!({ "sessionId": 2, "cursor": 5 }), 7)
            .await
            .expect("读取成功");
        assert_eq!(outcome.structured["text"], "中文");
        assert_eq!(outcome.structured["content"], "中文");
        assert_eq!(outcome.structured["truncated"], true);
        assert_eq!(outcome.structured["bytes"], 6);
        assert_eq!(outcome.structured["totalBytes"], Value::Null);
        assert_eq!(outcome.structured["cursor"], 12);
        assert_eq!(outcome.structured["source"], SOURCE_ADHOC);
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_SSH_READ);
                assert_eq!(params["sessionId"], 2);
                assert_eq!(params["cursor"], 5);
                assert_eq!(params["maxBytes"], 7);
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }
    }

    /// 游标别名 sinceOffset 生效，cursor 缺省时用它。
    #[tokio::test]
    async fn ssh_read_accepts_since_offset_alias() {
        let core = ScriptedCore::new(Ok(json!({ "text": "", "cursor": 42 })));
        run_ssh_read(&core, &json!({ "sessionId": 2, "sinceOffset": 42 }), 64)
            .await
            .expect("读取成功");
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { params, .. } => {
                assert_eq!(params["cursor"], 42);
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }
    }

    /// 写入：newline=true 自动补换行；bytes 不含补出的换行，appendedNewline 说明补了。
    #[tokio::test]
    async fn ssh_write_newline_appends() {
        let core = ScriptedCore::new(Ok(json!({})));
        let outcome =
            run_ssh_write(&core, &json!({ "sessionId": 2, "data": "ls", "newline": true }))
                .await
                .expect("写入成功");
        assert_eq!(outcome.structured["bytes"], 2);
        assert_eq!(outcome.structured["appendedNewline"], true);
        assert_eq!(outcome.structured["source"], SOURCE_ADHOC);
        match &core.take_seen()[0] {
            CoreCommand::SessionCommand { command, params } => {
                assert_eq!(command, COMMAND_SSH_WRITE);
                assert_eq!(params["data"], "ls\n");
            }
            other => panic!("期望 SessionCommand，收到 {other:?}"),
        }
    }

    /// 改窗口：列或行越界在工具层拒绝。
    #[tokio::test]
    async fn ssh_resize_rejects_out_of_range() {
        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_ssh_resize(&core, &json!({ "sessionId": 2, "cols": 0, "rows": 32 }))
            .await
            .expect_err("列数越界");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// 关闭会话：SSH 与通用关闭各走自己的命令名。
    #[tokio::test]
    async fn close_tools_dispatch_own_commands() {
        let core = ScriptedCore::new(Ok(json!({})));
        run_ssh_close(&core, &json!({ "sessionId": 5 })).await.expect("关闭 PTY");
        run_session_close(&core, &json!({ "sessionId": 5 })).await.expect("关闭会话");
        let seen = core.take_seen();
        let commands: Vec<&str> = seen
            .iter()
            .map(|command| match command {
                CoreCommand::SessionCommand { command, .. } => command.as_str(),
                other => panic!("期望 SessionCommand，收到 {other:?}"),
            })
            .collect();
        assert_eq!(commands, vec![COMMAND_SSH_CLOSE, COMMAND_SESSION_CLOSE]);
    }

    /// 删除不存在的目标按幂等成功返回：removed:false，不是错误。
    #[tokio::test]
    async fn target_delete_missing_is_idempotent() {
        let core = ScriptedCore::new(Err(ToolError::not_found("目标不存在")));
        let outcome =
            run_target_delete(&core, &json!({ "targetId": 9 })).await.expect("重复删除不报错");
        assert_eq!(outcome.structured["removed"], false);
        assert_eq!(outcome.structured["targetId"], 9);
        assert_eq!(outcome.structured["source"], SOURCE_TARGET);
    }

    /// 关闭不存在的会话按幂等成功返回：closed:false，不是错误。
    #[tokio::test]
    async fn session_close_missing_is_idempotent() {
        let core = ScriptedCore::new(Err(ToolError::not_found("会话不存在")));
        let outcome =
            run_session_close(&core, &json!({ "sessionId": 11 })).await.expect("重复关闭不报错");
        assert_eq!(outcome.structured["closed"], false);
        assert_eq!(outcome.structured["sessionId"], 11);
        assert_eq!(outcome.structured["source"], SOURCE_ADHOC);
    }

    /// `id` 与 `targetId` 指向同一字段：任给其一都能执行，冲突时拒绝。
    #[tokio::test]
    async fn target_id_alias_accepts_both() {
        let core = ScriptedCore::new(Ok(json!({
            "exitStatus": 0,
            "stdout": "",
            "stderr": "",
        })));
        run_ssh_exec(&core, &json!({ "id": 9, "command": "true" }), 64)
            .await
            .expect("别名 id 可用");
        run_ssh_exec(&core, &json!({ "targetId": 10, "command": "true" }), 64)
            .await
            .expect("targetId 可用");
        let sent: Vec<u64> = core
            .take_seen()
            .iter()
            .map(|command| match command {
                CoreCommand::SessionCommand { params, .. } => params["targetId"].as_u64().unwrap(),
                other => panic!("期望 SessionCommand，收到 {other:?}"),
            })
            .collect();
        assert_eq!(sent, vec![9, 10]);

        let core = ScriptedCore::new(Ok(json!({})));
        let error = run_ssh_exec(&core, &json!({ "id": 9, "targetId": 10, "command": "true" }), 64)
            .await
            .expect_err("两个别名冲突");
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(core.take_seen().is_empty());
    }

    /// remote_list / remote_session_list / remote_ssh_exec 都带 source，取值只能是 target 或 adhoc。
    #[tokio::test]
    async fn three_results_carry_source() {
        let allowed = [SOURCE_TARGET, SOURCE_ADHOC];
        let check = |value: &Value, want: &str| {
            let source = value["source"].as_str().expect("source 是字符串");
            assert!(allowed.contains(&source), "非法 source：{source}");
            assert_eq!(source, want);
        };

        let core = ScriptedCore::new(Ok(json!({ "targets": [] })));
        check(&run_list(&core).await.expect("列出目标").structured, SOURCE_TARGET);
        let core = ScriptedCore::new(Ok(json!({ "sessions": [] })));
        check(&run_session_list(&core).await.expect("列出会话").structured, SOURCE_ADHOC);
        let core = ScriptedCore::new(Ok(json!({ "exitStatus": 0, "stdout": "", "stderr": "" })));
        let executed = run_ssh_exec(&core, &json!({ "targetId": 7, "command": "true" }), 64)
            .await
            .expect("执行成功");
        check(&executed.structured, SOURCE_TARGET);
    }
}
