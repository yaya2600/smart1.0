//! 远程目标（SSH / RDP）会话命令：AI 工具层走强类型 `CoreCommand` 直接落到本文件，
//! Tauri 命令层同样直调强类型方法；`handle()` 保留为旧 JSON 参数形状的兼容层。
//! 覆盖：list_targets / ssh_exec / session_list / rdp_open|frame|input / target_upsert /
//! target_delete / ssh_open|read|write|resize|close / session_close /
//! sftp_list|read|write|mkdir|remove|rename（委托 `remote_sftp.rs`）。

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::remote::input::RdpInputEvent;
use smartlink_core::remote::ssh::{SshAuth, SshClient};
use smartlink_core::remote::targets::{parse_protocol, protocol_as_str};
use smartlink_core::remote::{
    REMOTE_LOG_TARGET, RemoteProtocol, RemoteSessionId, RemoteTargetDraft, SessionState,
};

use super::Core;

/// 数据库读写失败的统一错误码；前端与 AI 都按这个码判断「重试无意义」。
const DB_ERROR_CODE: &str = "DB_ERROR";
/// SSH 执行超时（秒）：下限 1，上限 300（更长的活应改用持久 PTY），缺省 60。
const MIN_TIMEOUT_SECS: u64 = 1;
const MAX_TIMEOUT_SECS: u64 = 300;
const DEFAULT_TIMEOUT_SECS: u64 = 60;
/// 目标 id 与会话号都从 1 开始；0 保留为「未分配」哨兵，避免误命中空行。
const MIN_TARGET_ID: i64 = 1;
const MIN_SESSION_ID: u64 = 1;
/// TCP 端口合法区间：0 无意义，65536 越界；内联连接缺省走 SSH 惯例 22。
const MIN_PORT: u16 = 1;
const MAX_PORT: u16 = 65535;
const DEFAULT_SSH_PORT: u16 = 22;
/// PTY 尺寸上下限与默认值，与 AI 工具层 `remote` 工具的校验口径一致。
/// 上限 1000 是终端模拟器的实用上限，再大只会让远端渲染错位。
const MIN_PTY_COLS: u16 = 1;
const MAX_PTY_COLS: u16 = 1000;
const DEFAULT_PTY_COLS: u16 = 120;
const MIN_PTY_ROWS: u16 = 1;
const MAX_PTY_ROWS: u16 = 1000;
const DEFAULT_PTY_ROWS: u16 = 32;
/// 单次读取预算：至少 1 字节，最多 1 MiB；核心层单次最多回 64 KiB。
const MIN_READ_BYTES: usize = 1;
const MAX_READ_BYTES: usize = 1024 * 1024;

/// 强类型结果序列化失败时使用的错误码；前端按此码区分「后端失败」与「回包编码失败」。
const SERIALIZE_FAILED_CODE: &str = "SERIALIZE_FAILED";

/// 打开远程会话（SSH / RDP）的强类型返回视图。
///
/// 字段与旧派发层 JSON 回包同形：`sessionId` / `host` / `port` / `username`；
/// RDP 复用同主机已有会话时追加 `reused: true`（其余情况不序列化该键）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteOpenView {
    /// 会话标识，进程内唯一。
    pub session_id: u64,
    /// 目标主机原文。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// RDP 同主机复用标记；`None` 时不输出该键，保持旧回包形状。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused: Option<bool>,
}

/// 把会话打开视图序列化成旧 JSON 回包。
pub(super) fn open_view_json(view: &RemoteOpenView) -> Result<Value, ToolError> {
    serde_json::to_value(view).map_err(|error| {
        ToolError::api(SERIALIZE_FAILED_CODE, format!("序列化会话打开回包失败：{error}"))
    })
}

/// `remote.*` 会话命令的统一入口；`None` 表示命令名不归这里，交回上层继续匹配。
/// `Some(Err(..))` 表示命令命中但执行失败（参数错误也算失败）。
/// 强类型 `CoreCommand` 已直连各 `*_typed` 入口，这里保留为旧 JSON 参数
/// 形状的兼容层。
#[allow(dead_code)]
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "remote.list_targets" => list_targets(core).await,
        "remote.ssh_exec" => ssh_exec(core, params).await,
        "remote.target_upsert" => target_upsert(core, params).await,
        "remote.target_delete" => target_delete(core, params).await,
        "remote.ssh_open" => ssh_open(core, params).await,
        "remote.ssh_read" => ssh_read(core, params).await,
        "remote.ssh_write" => ssh_write(core, params).await,
        "remote.ssh_resize" => ssh_resize(core, params).await,
        "remote.ssh_close" => ssh_close(core, params).await,
        "remote.session_close" => session_close(core, params).await,
        // 会话快照只读内存表，不碰数据库也不碰 socket，无需等待。
        "remote.session_list" => session_list(core),
        // RDP 三个命令另起文件：本文件已到行数上限，只保留 SSH 与会话表逻辑。
        "remote.rdp_open" => super::remote_rdp::rdp_open(core, params).await,
        "remote.rdp_frame" => super::remote_rdp::rdp_frame(core, params).await,
        "remote.rdp_input" => super::remote_rdp::rdp_input(core, params).await,
        // SFTP 六个命令另起文件：与 RDP 同理，本文件已到行数上限，只保留委派入口。
        "remote.sftp_list" => super::remote_sftp::sftp_list(core, params).await,
        "remote.sftp_read" => super::remote_sftp::sftp_read(core, params).await,
        "remote.sftp_write" => super::remote_sftp::sftp_write(core, params).await,
        "remote.sftp_mkdir" => super::remote_sftp::sftp_mkdir(core, params).await,
        "remote.sftp_remove" => super::remote_sftp::sftp_remove(core, params).await,
        "remote.sftp_rename" => super::remote_sftp::sftp_rename(core, params).await,
        // 不认识的命令交回上层，继续匹配其它业务模块。
        _ => return None,
    };
    Some(out)
}

/// 取必填字符串参数；缺失与类型错误都归为参数错误，不 panic。
pub(super) fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid(format!("缺少字符串参数 `{key}`")))
}

/// 取可选字符串参数；`null` 与缺失等价，非字符串直接报参数错误。
pub(super) fn opt_str<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, ToolError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是字符串"))),
    }
}

/// 取可选无符号整数参数；`null` 与缺失等价，其余非整数一律报参数错误。
pub(super) fn opt_u64(params: &Value, key: &str) -> Result<Option<u64>, ToolError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| ToolError::invalid(format!("参数 `{key}` 必须是非负整数"))),
    }
}

/// 取可选布尔参数；`null` 与缺失等价，非布尔值直接报参数错误。
pub(super) fn opt_bool(params: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是布尔值"))),
    }
}

/// 取必填布尔参数。
pub(super) fn req_bool(params: &Value, key: &str) -> Result<bool, ToolError> {
    opt_bool(params, key)?.ok_or_else(|| ToolError::invalid(format!("缺少布尔参数 `{key}`")))
}

/// 取可选 i64 参数并夹下限；负数 id 这类输入在入口就挡掉。
pub(super) fn opt_i64(params: &Value, key: &str, min: i64) -> Result<Option<i64>, ToolError> {
    let Some(value) = params.get(key).filter(|value| !value.is_null()) else { return Ok(None) };
    let number =
        value.as_i64().ok_or_else(|| ToolError::invalid(format!("参数 `{key}` 必须是整数")))?;
    if number < min {
        return Err(ToolError::invalid(format!("参数 `{key}` 必须 ≥ {min}")));
    }
    Ok(Some(number))
}

/// 取必填无符号整数参数并校验下限（会话号、游标等）。
pub(super) fn req_u64(params: &Value, key: &str, min: u64) -> Result<u64, ToolError> {
    let number = opt_u64(params, key)?
        .ok_or_else(|| ToolError::invalid(format!("缺少非负整数参数 `{key}`")))?;
    if number < min {
        return Err(ToolError::invalid(format!("参数 `{key}` 必须 ≥ {min}")));
    }
    Ok(number)
}

/// 取可选 u16 参数，同时校验闭区间（端口、PTY 行列都走这里）。
pub(super) fn opt_u16(
    params: &Value,
    key: &str,
    min: u16,
    max: u16,
) -> Result<Option<u16>, ToolError> {
    let Some(number) = opt_u64(params, key)? else { return Ok(None) };
    if !(u64::from(min)..=u64::from(max)).contains(&number) {
        return Err(ToolError::invalid(format!("参数 `{key}` 必须在 {min}..={max} 之间")));
    }
    let value = u16::try_from(number)
        .map_err(|_| ToolError::invalid(format!("参数 `{key}` 超出 16 位整数范围")))?;
    Ok(Some(value))
}

/// 取必填 u16 参数。
pub(super) fn req_u16(params: &Value, key: &str, min: u16, max: u16) -> Result<u16, ToolError> {
    opt_u16(params, key, min, max)?
        .ok_or_else(|| ToolError::invalid(format!("缺少整数参数 `{key}`")))
}

/// 取必填 usize 参数并校验闭区间（读取预算）。
pub(super) fn req_usize(
    params: &Value,
    key: &str,
    min: usize,
    max: usize,
) -> Result<usize, ToolError> {
    let number = usize::try_from(req_u64(params, key, 0)?)
        .map_err(|_| ToolError::invalid(format!("参数 `{key}` 超出平台可表示范围")))?;
    if !(min..=max).contains(&number) {
        return Err(ToolError::invalid(format!("参数 `{key}` 必须在 {min}..={max} 之间")));
    }
    Ok(number)
}

/// 仓储错误统一包成 `DB_ERROR`，文案保留动作，便于日志定位是哪一步失败。
pub(super) fn db_error(action: &str, error: impl std::fmt::Display) -> ToolError {
    ToolError::api(DB_ERROR_CODE, format!("{action}失败：{error}"))
}

/// 强类型保存远程目标的入参（`CoreCommand::RemoteTargetUpsert` 与 JSON 入口共用）。
pub(super) struct TargetUpsertArgs {
    /// 更新时的目标主键；新增时为 `None`。
    pub id: Option<i64>,
    /// 协议原文（`ssh` / `rdp`）。
    pub protocol: String,
    /// 目标主机。
    pub host: String,
    /// 目标端口。
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// 显示标题；`None` 或空白时回落为 `username@host`。
    pub title: Option<String>,
    /// 明文口令；给了就先转存保险箱。
    pub password: Option<String>,
    /// 凭据保险箱引用。
    pub credential_ref: Option<String>,
}

/// 把明文口令写进保险箱并返回引用；没给 `password` 时直接用调用方的 `credentialRef`，口令不写日志。
async fn resolve_credential_ref(
    core: &Core,
    password: Option<&str>,
    credential_ref: Option<&str>,
) -> Result<Option<String>, ToolError> {
    if let Some(secret) = password {
        let reference =
            core.remote_vault.put(secret).await.map_err(|error| db_error("保存远程凭据", error))?;
        return Ok(Some(reference));
    }
    Ok(credential_ref.map(str::to_owned))
}

/// 保存远程目标（强类型直调）；JSON 入口只做参数解析后落到这里。
pub(super) async fn target_upsert_typed(
    core: &Core,
    args: TargetUpsertArgs,
) -> Result<Value, ToolError> {
    tracing::info!(target: REMOTE_LOG_TARGET, command = "remote.target_upsert", "处理远程目标保存命令");
    if let Some(id) = args.id
        && id < MIN_TARGET_ID
    {
        return Err(ToolError::invalid(format!("参数 `id` 必须 ≥ {MIN_TARGET_ID}")));
    }
    let protocol = parse_protocol(&args.protocol)
        .map_err(|error| ToolError::invalid(format!("参数 `protocol` 非法：{error}")))?;
    if !(MIN_PORT..=MAX_PORT).contains(&args.port) {
        return Err(ToolError::invalid(format!("参数 `port` 必须在 {MIN_PORT}..={MAX_PORT} 之间")));
    }
    let host = args.host;
    let port = args.port;
    let username = args.username;
    // 标题留空时回落到 `username@host`，列表里至少不是一片空白。
    let title = match args.title.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => raw.to_owned(),
        _ => format!("{username}@{host}"),
    };
    // 先判存在：`RemoteTargets::update` 对缺行只回 Internal，NOT_FOUND 语义在这里补。
    let existing = match args.id {
        Some(id) => {
            let row = core.remote_targets.get(id).await.map_err(|e| db_error("读取远程目标", e))?;
            Some(row.ok_or_else(|| ToolError::not_found(format!("远程目标 {id} 不存在")))?)
        }
        None => None,
    };
    let reference =
        resolve_credential_ref(core, args.password.as_deref(), args.credential_ref.as_deref())
            .await?;
    let has_credential = reference.is_some()
        || existing.as_ref().is_some_and(|target| target.credential_ref.is_some());
    let draft = RemoteTargetDraft {
        protocol,
        host: host.clone(),
        port,
        username: username.clone(),
        title: title.clone(),
    };
    let saved_id = match existing {
        Some(target) => {
            core.remote_targets
                .update(target.id, &draft)
                .await
                .map_err(|e| db_error("更新远程目标", e))?;
            // `update` 不动 credential_ref，口令更新必须单独写一次。
            if let Some(reference) = reference.as_deref() {
                core.remote_targets
                    .set_credential_ref(target.id, Some(reference))
                    .await
                    .map_err(|e| db_error("更新远程凭据引用", e))?;
            }
            target.id
        }
        None => core
            .remote_targets
            .create(&draft, reference.as_deref())
            .await
            .map_err(|e| db_error("新建远程目标", e))?,
    };
    tracing::info!(target: REMOTE_LOG_TARGET, target_id = saved_id, protocol = protocol_as_str(protocol), "远程目标已保存");
    Ok(json!({
        "id": saved_id, "protocol": protocol_as_str(protocol), "host": host,
        "port": port, "username": username, "title": title, "hasCredential": has_credential,
    }))
}

/// 新增或更新一个远程目标，回包必带 `id`（新建用 `create` 的返回值）。
async fn target_upsert(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let args = TargetUpsertArgs {
        id: opt_i64(params, "id", MIN_TARGET_ID)?,
        protocol: req_str(params, "protocol")?.to_owned(),
        host: req_str(params, "host")?.to_owned(),
        port: req_u16(params, "port", MIN_PORT, MAX_PORT)?,
        username: req_str(params, "username")?.to_owned(),
        title: opt_str(params, "title")?.map(str::to_owned),
        password: opt_str(params, "password")?.map(str::to_owned),
        credential_ref: opt_str(params, "credentialRef")?.map(str::to_owned),
    };
    target_upsert_typed(core, args).await
}

/// 删除远程目标；缺行先判成 NOT_FOUND，删除本身按幂等处理。
async fn target_delete(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // `targetId` 以无符号取参，下限与目标 id 同源（1）。
    let target_id = req_u64(params, "targetId", MIN_TARGET_ID as u64)?;
    let target_id = i64::try_from(target_id)
        .map_err(|_| ToolError::invalid("参数 `targetId` 超出 64 位有符号整数范围"))?;
    target_delete_typed(core, target_id).await
}

/// 强类型删除远程目标，供 `CoreCommand::RemoteTargetDelete` 与 JSON 包装层复用。
pub(super) async fn target_delete_typed(core: &Core, target_id: i64) -> Result<Value, ToolError> {
    if target_id < MIN_TARGET_ID {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    tracing::info!(target: REMOTE_LOG_TARGET, target_id, "处理远程目标删除命令");
    core.remote_targets
        .get(target_id)
        .await
        .map_err(|e| db_error("读取远程目标", e))?
        .ok_or_else(|| ToolError::not_found(format!("远程目标 {target_id} 不存在")))?;
    core.delete_remote_target(target_id).await.map_err(|e| db_error("删除远程目标", e))?;
    Ok(json!({ "deleted": true }))
}

/// SSH 会话的目标来源：已保存目标主键或内联连接参数。
enum SshTarget {
    /// 已保存的远程目标主键，以目标簿为准并刷新最近使用。
    Saved(i64),
    /// 内联连接参数，`host` / `username` 已校验非空，端口已按合法区间校验。
    Inline {
        /// 目标主机。
        host: String,
        /// 登录用户名。
        username: String,
        /// 目标端口（未给时已回落为默认 22）。
        port: u16,
    },
}

/// 一次 SSH 会话打开请求。
///
/// 目标来源二选一；尺寸已按合法区间夹好，口令优先级由 [`ssh_open_request`] 统一处理。
struct SshOpenRequest {
    /// 目标来源。
    target: SshTarget,
    /// PTY 列数。
    cols: u16,
    /// PTY 行数。
    rows: u16,
    /// 内联口令；优先于保险箱引用。
    password: Option<String>,
    /// 内联或从目标簿取出的凭据引用。
    credential_ref: Option<String>,
}

/// 强类型 SSH 会话打开入参（`CoreCommand::RemoteSshOpen` 与 JSON 入口共用）。
pub(super) struct SshOpenArgs {
    /// 已保存目标主键；`None` 表示内联连接。
    pub target_id: Option<i64>,
    /// 内联连接的主机；给了 `target_id` 时忽略。
    pub host: Option<String>,
    /// 内联连接的端口；`None` 时回落 22。
    pub port: Option<u16>,
    /// 内联连接的登录用户名；给了 `target_id` 时忽略。
    pub username: Option<String>,
    /// PTY 列数。
    pub cols: u16,
    /// PTY 行数。
    pub rows: u16,
    /// 内联明文口令；优先于保险箱引用。
    pub password: Option<String>,
    /// 凭据保险箱引用。
    pub credential_ref: Option<String>,
}

/// 强类型打开 SSH PTY 会话；规则与 JSON 入口共用 [`ssh_open_request`]。
pub(super) async fn ssh_open_typed(core: &Core, args: SshOpenArgs) -> Result<Value, ToolError> {
    tracing::info!(target: REMOTE_LOG_TARGET, command = "remote.ssh_open", "处理 SSH 会话打开命令");
    if let Some(id) = args.target_id
        && id < MIN_TARGET_ID
    {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    if !(MIN_PTY_COLS..=MAX_PTY_COLS).contains(&args.cols) {
        return Err(ToolError::invalid(format!(
            "参数 `cols` 必须在 {MIN_PTY_COLS}..={MAX_PTY_COLS} 之间"
        )));
    }
    if !(MIN_PTY_ROWS..=MAX_PTY_ROWS).contains(&args.rows) {
        return Err(ToolError::invalid(format!(
            "参数 `rows` 必须在 {MIN_PTY_ROWS}..={MAX_PTY_ROWS} 之间"
        )));
    }
    let target = match args.target_id {
        Some(id) => SshTarget::Saved(id),
        None => {
            let host = args
                .host
                .ok_or_else(|| ToolError::invalid("缺少 `targetId`，也没有内联的 `host`"))?;
            let username =
                args.username.ok_or_else(|| ToolError::invalid("内联连接必须提供 `username`"))?;
            let port = args.port.unwrap_or(DEFAULT_SSH_PORT);
            if !(MIN_PORT..=MAX_PORT).contains(&port) {
                return Err(ToolError::invalid(format!(
                    "参数 `port` 必须在 {MIN_PORT}..={MAX_PORT} 之间"
                )));
            }
            SshTarget::Inline { host, username, port }
        }
    };
    let view = ssh_open_request(
        core,
        SshOpenRequest {
            target,
            cols: args.cols,
            rows: args.rows,
            password: args.password,
            credential_ref: args.credential_ref,
        },
    )
    .await?;
    open_view_json(&view)
}

/// 打开一条交互式 SSH PTY 会话，回包必带数字 `sessionId`。
async fn ssh_open(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let target_id = opt_i64(params, "targetId", MIN_TARGET_ID)?;
    let cols = opt_u16(params, "cols", MIN_PTY_COLS, MAX_PTY_COLS)?.unwrap_or(DEFAULT_PTY_COLS);
    let rows = opt_u16(params, "rows", MIN_PTY_ROWS, MAX_PTY_ROWS)?.unwrap_or(DEFAULT_PTY_ROWS);
    let password = opt_str(params, "password")?.map(str::to_owned);
    let credential_ref = opt_str(params, "credentialRef")?.map(str::to_owned);

    // 有 targetId 时不解析内联字段，保持旧行为：内联字段只作兜底。
    let (host, username, port) = match target_id {
        Some(_) => (None, None, None),
        None => {
            let host = opt_str(params, "host")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("缺少 `targetId`，也没有内联的 `host`"))?;
            let username = opt_str(params, "username")?
                .map(str::to_owned)
                .ok_or_else(|| ToolError::invalid("内联连接必须提供 `username`"))?;
            let port = opt_u16(params, "port", MIN_PORT, MAX_PORT)?;
            (Some(host), Some(username), port)
        }
    };
    ssh_open_typed(
        core,
        SshOpenArgs { target_id, host, port, username, cols, rows, password, credential_ref },
    )
    .await
}

/// 强类型按已保存目标打开 SSH PTY 会话；规则与 JSON 入口共用 [`ssh_open_request`]。
pub(super) async fn ssh_open_target_typed(
    core: &Core,
    target_id: i64,
) -> Result<RemoteOpenView, ToolError> {
    // 与 JSON 入口 `opt_i64(.., "targetId", MIN_TARGET_ID)` 保持同一校验与文案。
    if target_id < MIN_TARGET_ID {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    ssh_open_request(
        core,
        SshOpenRequest {
            target: SshTarget::Saved(target_id),
            cols: DEFAULT_PTY_COLS,
            rows: DEFAULT_PTY_ROWS,
            password: None,
            credential_ref: None,
        },
    )
    .await
}

/// 打开 SSH PTY 会话的业务实现：目标解析、口令取值、建连与 SFTP 登记都在这里。
async fn ssh_open_request(
    core: &Core,
    request: SshOpenRequest,
) -> Result<RemoteOpenView, ToolError> {
    let SshOpenRequest { target, cols, rows, mut password, mut credential_ref } = request;

    // 有 targetId 时以目标簿为准，内联字段只作兜底；命中目标顺手刷新「最近使用」。
    let (host, port, username, title) = match target {
        SshTarget::Saved(id) => {
            let target = core
                .remote_targets
                .get(id)
                .await
                .map_err(|e| db_error("读取远程目标", e))?
                .ok_or_else(|| ToolError::not_found(format!("远程目标 {id} 不存在")))?;
            if !matches!(target.protocol, RemoteProtocol::Ssh) {
                return Err(ToolError::invalid("该目标不是 SSH 协议"));
            }
            credential_ref = credential_ref.or_else(|| target.credential_ref.clone());
            // 刷新失败不该挡住建连。
            if let Err(error) = core.remote_targets.touch(id).await {
                tracing::warn!(target: REMOTE_LOG_TARGET, %error, "刷新远程目标最近使用时间失败");
            }
            let title = if target.title.trim().is_empty() {
                format!("{}@{}", target.username, target.host)
            } else {
                target.title
            };
            (target.host, target.port, target.username, title)
        }
        SshTarget::Inline { host, username, port } => {
            let title = format!("{username}@{host}");
            (host, port, username, title)
        }
    };

    // 口令优先级：内联 `password` > 内联 `credentialRef` > 目标自带的引用。
    let password = match password.take() {
        Some(secret) => secret,
        None => {
            let reference = credential_ref.ok_or_else(|| {
                ToolError::invalid("缺少口令：请提供 `password` 或 `credentialRef`")
            })?;
            core.remote_vault
                .get(&reference)
                .await
                .map_err(|e| db_error("读取远程凭据", e))?
                .ok_or_else(|| ToolError::not_found("凭据保险箱里找不到该目标的口令"))?
                .to_string()
        }
    };

    // 同一主机 + 同一登录账号只留一条 SSH 会话：重复点连接 / 右键终端时复用已就绪且存活的会话，
    // 避免每次打开都新建一条重复连接和重复标签；残留的失败/失活会话先收尾再重建。
    // 不同账号共享同一 host:port 时绝不互相复用，也不关闭对方的存活会话。
    let normalized_user = username.trim().to_ascii_lowercase();
    let lock_key = format!("ssh:{}:{}:{}", host.trim().to_ascii_lowercase(), port, normalized_user);
    let _open_guard = core.rdp_open_guard(&lock_key).await;
    let same_target: Vec<_> = core
        .remote
        .list()
        .into_iter()
        .filter(|info| {
            info.protocol == RemoteProtocol::Ssh
                && info.port == port
                && info.host.trim().eq_ignore_ascii_case(host.trim())
        })
        .collect();
    let mut reusable = None;
    let mut stale = Vec::new();
    for info in same_target {
        let alive =
            matches!(info.state, SessionState::Ready) && core.remote_pty.is_alive(info.id.get());
        if alive {
            // 存活会话按用户名隔离：同账号只保留第一条可复用，其余重复存活会话收尾关闭；
            // 其他账号的存活会话保持原样既不复用也不关闭。
            if !core.remote_pty.matches_user(info.id.get(), &username) {
                continue;
            }
            if reusable.is_none() {
                reusable = Some(info);
            } else {
                stale.push(info);
            }
        } else {
            stale.push(info);
        }
    }
    for info in &stale {
        let stale_id = info.id.get();
        if let Err(error) = core.remote_pty.close(stale_id).await {
            tracing::warn!(
                target: REMOTE_LOG_TARGET,
                session_id = stale_id,
                %error,
                "关闭同主机残留 SSH 会话失败"
            );
        }
        if let Err(error) = core.remote_sftp.close(info.id).await {
            tracing::warn!(
                target: REMOTE_LOG_TARGET,
                session_id = stale_id,
                %error,
                "关闭同主机残留 SSH SFTP 失败"
            );
        }
        core.remote.remove(info.id);
        tracing::info!(
            target: REMOTE_LOG_TARGET,
            session_id = stale_id,
            host = %host,
            port,
            state = info.state.as_str(),
            "SSH 同主机单会话：关闭失效会话 session_id={stale_id} 后重建"
        );
    }
    if let Some(info) = reusable {
        let reused_id = info.id.get();
        tracing::info!(
            target: REMOTE_LOG_TARGET,
            session_id = reused_id,
            host = %host,
            port,
            state = info.state.as_str(),
            "SSH 同主机单会话：复用 session_id={reused_id}"
        );
        return Ok(RemoteOpenView {
            session_id: reused_id,
            host,
            port,
            username,
            reused: Some(true),
        });
    }

    let session = core.remote.allocate(RemoteProtocol::Ssh, host.clone(), port, title);
    let session_id = session.get();
    if let Err(error) = core
        .remote_pty
        .open(session_id, &host, port, &username, &password, u32::from(cols), u32::from(rows))
        .await
    {
        // 建连失败必须把状态推到 Failed，否则前端会一直停在「连接中」。
        core.remote.set_state(session, SessionState::Failed);
        return Err(ToolError::api(error.code(), format!("SSH PTY 建连失败：{error}")));
    }
    // SFTP 与 PTY 各走一条独立 SSH 连接（PTY 的 handle 不对外暴露，无法复用）；
    // 登记参数并先完成 SFTP 建连再把会话状态翻到 Ready，确保前端收到 ready 快照时
    // 终端与文件面板都已经就绪（SFTP 失败仅告警降级，不影响终端进入 Ready）。
    core.remote_sftp.register_connection(
        session,
        host.clone(),
        port,
        username.clone(),
        SshAuth::Password(zeroize::Zeroizing::new(password)),
    );
    if let Err(error) = core.remote_sftp.open(session).await {
        tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "SFTP 建连失败，仅影响文件面板");
    }
    core.remote.set_state(session, SessionState::Ready);
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, host = %host, port, "SSH 会话已就绪");
    Ok(RemoteOpenView { session_id, host, port, username, reused: None })
}

/// 按绝对游标读取 PTY 增量；截断时游标只推进到实际返回的字节末尾。
async fn ssh_read(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let cursor = req_u64(params, "cursor", 0)?;
    let max_bytes = req_usize(params, "maxBytes", MIN_READ_BYTES, MAX_READ_BYTES)?;
    ssh_read_typed(core, session_id, cursor, max_bytes).await
}

/// 强类型按游标读取 SSH PTY 增量。
pub(super) async fn ssh_read_typed(
    core: &Core,
    session_id: u64,
    cursor: u64,
    max_bytes: usize,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid(format!("参数 `sessionId` 必须 ≥ {MIN_SESSION_ID}")));
    }
    let max_bytes = max_bytes.clamp(MIN_READ_BYTES, MAX_READ_BYTES);
    let (bytes, end_cursor) = core
        .remote_pty
        .read(session_id, cursor)
        .await
        .map_err(|e| ToolError::api(e.code(), format!("读取 SSH PTY 失败：{e}")))?;
    let take = bytes.len().min(max_bytes);
    // `end_cursor` 是核心层窗口末端；本次只交回 `take` 字节，未交出的尾巴必须退回去，否则下次读会跳过。
    let next_cursor = end_cursor.saturating_sub((bytes.len() - take) as u64);
    let truncated = take < bytes.len();
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, bytes = take, truncated, "读取 SSH PTY 增量");
    Ok(json!({
        "text": String::from_utf8_lossy(&bytes[..take]), "cursor": next_cursor, "truncated": truncated,
    }))
}

/// 写入原始字节；换行由工具层决定，这里不再补。
async fn ssh_write(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let data = req_str(params, "data")?;
    ssh_write_typed(core, session_id, data).await
}

/// 强类型向 SSH PTY 写入原始数据。
pub(super) async fn ssh_write_typed(
    core: &Core,
    session_id: u64,
    data: &str,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid(format!("参数 `sessionId` 必须 ≥ {MIN_SESSION_ID}")));
    }
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, bytes = data.len(), "写入 SSH PTY");
    core.remote_pty
        .write(session_id, data.as_bytes())
        .await
        .map_err(|e| ToolError::api(e.code(), format!("写入 SSH PTY 失败：{e}")))?;
    Ok(json!({ "bytes": data.len() }))
}

/// 调整 PTY 尺寸；核心层签名是 `(rows, cols)`，与前端字段顺序相反，必须交换。
async fn ssh_resize(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    let cols = req_u16(params, "cols", MIN_PTY_COLS, MAX_PTY_COLS)?;
    let rows = req_u16(params, "rows", MIN_PTY_ROWS, MAX_PTY_ROWS)?;
    ssh_resize_typed(core, session_id, cols, rows).await
}

/// 强类型调整 SSH PTY 窗口尺寸。
pub(super) async fn ssh_resize_typed(
    core: &Core,
    session_id: u64,
    cols: u16,
    rows: u16,
) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid(format!("参数 `sessionId` 必须 ≥ {MIN_SESSION_ID}")));
    }
    if !(MIN_PTY_COLS..=MAX_PTY_COLS).contains(&cols) {
        return Err(ToolError::invalid(format!(
            "参数 `cols` 必须在 {MIN_PTY_COLS}..={MAX_PTY_COLS} 之间"
        )));
    }
    if !(MIN_PTY_ROWS..=MAX_PTY_ROWS).contains(&rows) {
        return Err(ToolError::invalid(format!(
            "参数 `rows` 必须在 {MIN_PTY_ROWS}..={MAX_PTY_ROWS} 之间"
        )));
    }
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, cols, rows, "调整 SSH PTY 尺寸");
    core.remote_pty
        .resize(session_id, u32::from(rows), u32::from(cols))
        .await
        .map_err(|e| ToolError::api(e.code(), format!("调整 SSH PTY 尺寸失败：{e}")))?;
    Ok(json!({ "cols": cols, "rows": rows }))
}

/// 关闭 SSH PTY；重复关闭按成功处理，会话表状态同步推到 Closed。
async fn ssh_close(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    ssh_close_typed(core, session_id).await
}

/// 强类型关闭 SSH PTY 会话。
pub(super) async fn ssh_close_typed(core: &Core, session_id: u64) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid(format!("参数 `sessionId` 必须 ≥ {MIN_SESSION_ID}")));
    }
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, "关闭 SSH PTY 会话");
    if let Err(error) = core.remote_pty.close(session_id).await {
        // 已断开 / 不存在都按已关闭处理，不把幂等操作报成失败。
        tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SSH PTY 收到错误，按已关闭处理");
    }
    let id = RemoteSessionId(session_id);
    // SFTP 是独立 SSH 连接，PTY 关掉后必须单独收尾；close 对未打开会话幂等。
    if let Err(error) = core.remote_sftp.close(id).await {
        tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SFTP 会话失败");
    }
    core.remote.set_state(id, SessionState::Closed);
    Ok(json!({ "closed": true }))
}

/// 按会话协议关闭底层连接，再从内存会话表移除记录。
async fn session_close(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let session_id = req_u64(params, "sessionId", MIN_SESSION_ID)?;
    session_close_typed(core, session_id).await
}

/// 强类型关闭任意协议的远程会话并从内存表移除。
pub(super) async fn session_close_typed(core: &Core, session_id: u64) -> Result<Value, ToolError> {
    if session_id < MIN_SESSION_ID {
        return Err(ToolError::invalid(format!("参数 `sessionId` 必须 ≥ {MIN_SESSION_ID}")));
    }
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, "处理远程会话关闭命令");
    let id = RemoteSessionId(session_id);
    let info = core
        .remote
        .get(id)
        .ok_or_else(|| ToolError::not_found(format!("远程会话 {session_id} 不存在")))?;
    match info.protocol {
        RemoteProtocol::Ssh => {
            if let Err(error) = core.remote_pty.close(session_id).await {
                tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SSH PTY 失败");
            }
            // SFTP 是独立连接，必须单独收尾；close 对未打开会话幂等。
            if let Err(error) = core.remote_sftp.close(id).await {
                tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 SFTP 会话失败");
            }
        }
        RemoteProtocol::Rdp => {
            if let Err(error) = core.remote_rdp.close(session_id).await {
                tracing::warn!(target: REMOTE_LOG_TARGET, session_id, %error, "关闭 RDP 会话失败");
            }
        }
    }
    core.remote.remove(id);
    Ok(json!({ "closed": true, "protocol": info.protocol.as_str() }))
}

/// 列出全部已保存的远程目标，并标注口令是否还在保险箱里；`credential_ref` 只是引用，
/// 口令可能已被单独删除，探测失败按「没有口令」算，让模型能区分「有引用但跑不起来」和「根本没有口令」。
pub(super) async fn list_targets(core: &Core) -> Result<Value, ToolError> {
    let targets = core.remote_targets.list().await.map_err(|e| db_error("读取远程目标列表", e))?;
    let mut items = Vec::with_capacity(targets.len());
    for target in targets {
        let has_credential = match target.credential_ref.as_deref() {
            None => false,
            Some(reference) => core.remote_vault.exists(reference).await.unwrap_or_else(|error| {
                tracing::warn!(target: REMOTE_LOG_TARGET, %error, "检查远程凭据存在性失败");
                false
            }),
        };
        items.push(json!({
            "id": target.id, "protocol": target.protocol.as_str(), "host": target.host,
            "port": target.port, "username": target.username, "title": target.title,
            "lastUsedAtMs": target.last_used_at_ms, "hasCredential": has_credential,
        }));
    }
    Ok(json!({ "targets": items }))
}

/// 在指定 SSH 目标上执行一条命令并等它跑完。
/// 口令从保险箱取出后直接移入 `SshAuth`（`Zeroizing<String>`），中途不复制、不写日志。
async fn ssh_exec(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let target_id = opt_i64(params, "targetId", MIN_TARGET_ID)?
        .ok_or_else(|| ToolError::invalid("缺少正整数参数 `targetId`"))?;
    let command = req_str(params, "command")?;
    let secs = params.get("timeoutSecs").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_SECS);
    ssh_exec_typed(core, target_id, command, secs).await
}

/// 强类型在指定 SSH 目标上执行单条命令。
pub(super) async fn ssh_exec_typed(
    core: &Core,
    target_id: i64,
    command: &str,
    timeout_secs: u64,
) -> Result<Value, ToolError> {
    if target_id < MIN_TARGET_ID {
        return Err(ToolError::invalid(format!("参数 `targetId` 必须 ≥ {MIN_TARGET_ID}")));
    }
    if command.trim().is_empty() {
        return Err(ToolError::invalid("`command` 不能为空"));
    }
    // 工具层已做过 1..300 校验；这里再夹一次是防御 GUI 直调时漏校验。
    let secs = timeout_secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);

    let target = core
        .remote_targets
        .get(target_id)
        .await
        .map_err(|e| db_error("读取远程目标", e))?
        .ok_or_else(|| ToolError::not_found(format!("远程目标 {target_id} 不存在")))?;
    if !matches!(target.protocol, RemoteProtocol::Ssh) {
        return Err(ToolError::invalid("该目标不是 SSH 协议"));
    }
    let reference =
        target.credential_ref.clone().ok_or_else(|| ToolError::invalid("该目标尚未保存口令"))?;
    let secret = core
        .remote_vault
        .get(&reference)
        .await
        .map_err(|e| db_error("读取远程凭据", e))?
        .ok_or_else(|| ToolError::not_found("凭据保险箱里找不到该目标的口令"))?;

    let auth = SshAuth::Password(secret);
    let output = SshClient::exec(
        &target.host,
        target.port,
        &target.username,
        &auth,
        command,
        Duration::from_secs(secs),
    )
    .await
    .map_err(|error| ToolError::api(error.code(), format!("SSH 执行失败：{error}")))?;

    // 成功执行才刷新「最近使用」；失败不写，免得失败目标被顶到列表前面。
    if let Err(error) = core.remote_targets.touch(target.id).await {
        tracing::warn!(target: REMOTE_LOG_TARGET, %error, "刷新远程目标最近使用时间失败");
    }

    // stdoutBytes / stderrBytes 是截断前的真实到达字节数；truncated 表示传输层
    // 已按 4 MiB 上限丢过尾部。工具层据此决定要不要提示调用方换分页方式。
    Ok(json!({
        "exitStatus": output.exit_status, "stdout": output.stdout,
        "stderr": output.stderr, "durationMs": output.duration_ms,
        "truncated": output.truncated,
        "stdoutBytes": output.stdout_bytes, "stderrBytes": output.stderr_bytes,
    }))
}

/// 列出进程内全部远程会话快照，按会话号升序（`RemoteManager::list` 已排序）。
///
/// 走 [`Core::remote_session_snapshot`]：先对账传输层已死的僵尸会话，
/// 再按终态保留期过滤，AI 与前端看到同一份集合。
pub(super) fn session_list(core: &Core) -> Result<Value, ToolError> {
    let sessions: Vec<Value> = core
        .remote_session_snapshot()
        .into_iter()
        .map(|info| {
            json!({
                "sessionId": info.id.get(), "protocol": info.protocol.as_str(), "host": info.host,
                "port": info.port, "title": info.title, "state": info.state.as_str(),
                "startedAtMs": info.started_at_ms,
            })
        })
        .collect();
    Ok(json!({ "sessions": sessions }))
}

/// 向已打开的 RDP 会话批量投递键鼠事件（AI 工具层 `screen_plan` 的唯一出口）。
///
/// 只服务图形桌面：SSH 会话直接拒绝，避免 AI 把像素坐标打到终端上。
pub(super) async fn rdp_input(
    core: &Core,
    session_id: u64,
    events: Vec<RdpInputEvent>,
) -> Result<Value, ToolError> {
    let info = core
        .remote
        .get(RemoteSessionId(session_id))
        .ok_or_else(|| ToolError::not_found(format!("远程会话 {session_id} 不存在")))?;
    if !matches!(info.protocol, RemoteProtocol::Rdp) {
        return Err(ToolError::invalid("该会话不是 RDP，输入通道只服务图形桌面"));
    }
    let sent = events.len();
    core.remote_rdp
        .input(session_id, events)
        .await
        .map_err(|error| ToolError::api(error.code(), format!("投递 RDP 键鼠事件失败：{error}")))?;
    tracing::info!(target: REMOTE_LOG_TARGET, session_id, sent, "已投递 RDP 键鼠事件");
    Ok(json!({ "sessionId": session_id, "sent": sent }))
}

/// 远程会话打开强类型入口：供 Tauri `remote_open` 直调，规则与 `remote.ssh_open`
/// / `remote.rdp_open` 会话命令共用同一份实现。
impl Core {
    /// 按已保存目标打开 SSH PTY 会话。
    pub async fn remote_open_ssh_typed(&self, target_id: i64) -> Result<RemoteOpenView, ToolError> {
        ssh_open_target_typed(self, target_id).await
    }

    /// 按已保存目标打开 RDP 图形桌面会话。
    pub async fn remote_open_rdp_typed(&self, target_id: i64) -> Result<RemoteOpenView, ToolError> {
        super::remote_rdp::rdp_open_target_typed(self, target_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 打开视图序列化后保持旧回包字段 `sessionId/host/port/username`；
    /// `reused` 只在 RDP 复用时出现，其余情况不输出该键。
    #[test]
    fn open_view_serializes_legacy_field_names() {
        let view = RemoteOpenView {
            session_id: 7,
            host: "10.0.0.1".to_owned(),
            port: 22,
            username: "root".to_owned(),
            reused: None,
        };
        let value = open_view_json(&view).expect("打开视图必须可序列化");
        assert_eq!(
            value,
            json!({ "sessionId": 7, "host": "10.0.0.1", "port": 22, "username": "root" })
        );

        let reused = RemoteOpenView {
            session_id: 8,
            host: "10.0.0.2".to_owned(),
            port: 3389,
            username: "administrator".to_owned(),
            reused: Some(true),
        };
        let value = open_view_json(&reused).expect("复用视图必须可序列化");
        assert_eq!(value["reused"], true);
    }

    /// 强类型入口对非法 targetId 与缺失目标的校验和文案与 JSON 入口一致。
    #[tokio::test]
    async fn typed_open_keeps_target_id_validation() {
        let core = Core::new_for_test().await;

        let error = core.remote_open_ssh_typed(0).await.expect_err("targetId=0 必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "参数 `targetId` 必须 ≥ 1");

        let error = core.remote_open_rdp_typed(0).await.expect_err("targetId=0 必须被拒绝");
        assert_eq!(error.code, "INVALID_ARGS");
        assert_eq!(error.message, "参数 `targetId` 必须 ≥ 1");

        let error = core.remote_open_ssh_typed(1).await.expect_err("不存在的目标必须报 NOT_FOUND");
        assert_eq!(error.code, "NOT_FOUND");
        assert_eq!(error.message, "远程目标 1 不存在");

        let error = core.remote_open_rdp_typed(1).await.expect_err("不存在的目标必须报 NOT_FOUND");
        assert_eq!(error.code, "NOT_FOUND");
        assert_eq!(error.message, "远程目标 1 不存在");
    }
}
