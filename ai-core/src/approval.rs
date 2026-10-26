//! 人工审批库：写工具的一次性授权、过期与审计。
//!
//! 设计约束（与 `docs/AI-OPERATOR-PLAN.md` §5 对齐）：
//! - 模型不能自我批准：写工具第一次调用只创建 `Pending` 记录并返回
//!   `APPROVAL_REQUIRED`，必须由人在本机 `red-cell-cli` 里批准；
//! - 批准后只下发一次 `consent_token`，模型必须用**完全相同的参数**重试；
//! - 审批库是追加式 JSONL，读的时候按事件回放；过期只在读取时推导，不写盘；
//! - 审计文件不记录命令正文，只记录工具名、风险、参数哈希与决策。
//!
//! 本模块不依赖 teamserver：MCP 进程与 CLI 通过同一个本地文件协作。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::{ErrorCode, ToolError};
use crate::policy::RiskLevel;

/// 审批库路径环境变量。测试与隔离环境用它指向临时目录。
pub const ENV_APPROVAL_STORE: &str = "RC_AI_APPROVAL_STORE";
/// 操作员名环境变量。MCP 与 CLI 必须使用同一个值，否则审批绑定不通过。
pub const ENV_OPERATOR: &str = "RC_AI_OPERATOR";
/// 下载目录环境变量；只影响 `file_download` 未显式给本地路径时的落盘位置。
pub const ENV_DOWNLOAD_DIR: &str = "RC_AI_DOWNLOAD_DIR";
/// 审批重试时携带的一次性 token 字段名。
pub const CONSENT_TOKEN_FIELD: &str = "consent_token";
/// 审批记录主键字段名。token 必须与 approval_id 一起使用，避免全局扫描。
pub const APPROVAL_ID_FIELD: &str = "approval_id";
/// 默认审批有效期：120 秒，够人看一眼并批准，又不至于长期悬挂。
pub const DEFAULT_TTL_SECS: u64 = 120;
/// 审批有效期上限：10 分钟。超过这个值必须重新发起审批。
pub const MAX_TTL_SECS: u64 = 600;
/// 审批列表默认返回条数。
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// 审批列表单次最多返回条数，避免一次读回无限历史。
pub const MAX_LIST_LIMIT: usize = 500;
/// 审批库文件默认相对路径。
const DEFAULT_STORE_RELATIVE: &str = "red-cell/ai/approvals.jsonl";
/// 审计目录相对路径。
const AUDIT_DIR_RELATIVE: &str = "audit";
/// 审计文件前缀。
const AUDIT_FILE_PREFIX: &str = "ai-audit-";
/// 默认下载目录相对路径。
const DEFAULT_DOWNLOAD_RELATIVE: &str = "red-cell/ai/downloads";
/// approval_id 随机字节数：24 字节 = 48 个十六进制字符，碰撞概率可忽略。
const APPROVAL_ID_RANDOM_BYTES: usize = 24;
/// consent token 随机字节数：32 字节 = 256 位。
const CONSENT_TOKEN_RANDOM_BYTES: usize = 32;
/// MCP 会话 ID 随机字节数。
const SESSION_ID_RANDOM_BYTES: usize = 12;

/// 审批状态。
///
/// 状态只会单向推进；`Executing` 与 `Unknown` 是“已经可能产生副作用”的
/// 分支，绝不允许自动重放。`release` 只允许把执行前的 `Executing` 放回
/// `Approved`，不改变 token 绑定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// 已创建，等待人工批准或拒绝。
    Pending,
    /// 已批准，token 已签发，等待模型原样重试。
    Approved,
    /// 人工拒绝；必须重新发起审批才能再次尝试。
    Denied,
    /// 已过期；需要重新发起审批。
    Expired,
    /// 已成功执行；token 不能重放。
    Used,
    /// 请求可能已经发出，但结果未知；禁止自动重放。
    Unknown,
    /// 正在执行；并发重试一律拒绝，避免重复副作用。
    Executing,
}

impl ApprovalStatus {
    /// 协议字符串，也是审批库落盘值。
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Used => "used",
            Self::Unknown => "unknown",
            Self::Executing => "executing",
        }
    }

    /// 是否是“不会再变化”的状态。`Approved` 仍可执行，`Executing` 可释放回
    /// `Approved`，两者都不算终态。
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Denied | Self::Expired | Self::Used | Self::Unknown)
    }
}

/// 一次审批记录。`args` 会落盘供人核对，但审计文件不会复制它。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    /// 审批主键（随机十六进制）。
    pub approval_id: String,
    /// 工具名。
    pub tool: String,
    /// 风险级别。
    pub risk: RiskLevel,
    /// 规范化参数哈希；排除审批字段与 null。
    pub args_sha256: String,
    /// 原始参数（已剔除 consent_token / approval_id 与 null）。
    pub args: Map<String, Value>,
    /// 面向人的摘要，不包含命令正文。
    pub summary: String,
    /// 关联 agent；监听器操作为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 危险操作必须精确匹配的目标标识（agent id 或 listener 名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 发起调用的操作员。
    pub operator: String,
    /// MCP 进程会话 ID。
    pub session_id: String,
    /// 当前状态。
    pub status: ApprovalStatus,
    /// 创建时间（Unix 秒）。
    pub created_unix: i64,
    /// 过期时间（Unix 秒）。
    pub expires_unix: i64,
    /// 人工决策时间（Unix 秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_unix: Option<i64>,
    /// 成功执行时间（Unix 秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_unix: Option<i64>,
    /// 拒绝原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// consent token 的 SHA-256；绝不落盘明文 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_sha256: Option<String>,
}

impl Approval {
    /// 按当前时间推导状态：只有 Pending/Approved 会因超时变成 Expired。
    #[must_use]
    pub fn effective(&self, now: i64) -> Self {
        let mut clone = self.clone();
        if matches!(clone.status, ApprovalStatus::Pending | ApprovalStatus::Approved)
            && now >= clone.expires_unix
        {
            clone.status = ApprovalStatus::Expired;
        }
        clone
    }

    /// 对外公开的 JSON：去掉 token 摘要，终态不再展示过期时间。
    #[must_use]
    pub fn public_json(&self) -> Value {
        let effective = self.effective(now_unix());
        let status = effective.status;
        let mut object = json!({
            "approval_id": effective.approval_id,
            "tool": effective.tool,
            "risk": effective.risk.as_str(),
            "args_sha256": effective.args_sha256,
            "args": effective.args,
            "summary": effective.summary,
            "operator": effective.operator,
            "session_id": effective.session_id,
            "status": status.as_str(),
            "created_at": format_rfc3339(effective.created_unix),
            "created_unix": effective.created_unix,
            "expires_unix": effective.expires_unix,
        });
        if let Some(map) = object.as_object_mut() {
            if let Some(agent_id) = &effective.agent_id {
                map.insert("agent_id".to_owned(), Value::String(agent_id.clone()));
            }
            if let Some(target) = &effective.target {
                map.insert("target".to_owned(), Value::String(target.clone()));
            }
            if let Some(decided) = effective.decided_unix {
                map.insert("decided_unix".to_owned(), Value::from(decided));
            }
            if let Some(used) = effective.used_unix {
                map.insert("used_unix".to_owned(), Value::from(used));
            }
            if let Some(reason) = &effective.reason {
                map.insert("reason".to_owned(), Value::String(reason.clone()));
            }
            if !status.is_terminal() {
                map.insert(
                    "expires_at".to_owned(),
                    Value::String(format_rfc3339(effective.expires_unix)),
                );
            }
        }
        object
    }
}

/// 人工决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// 批准并签发一次性 token。
    Approve,
    /// 拒绝。
    Deny,
}

/// 决策结果。`consent_token` 只在批准时出现，且只返回这一次。
#[derive(Debug, Clone)]
pub struct DecisionOutcome {
    /// 决策后的审批记录。
    pub approval: Approval,
    /// 一次性 token 明文；调用方必须立即展示给操作员，不要落盘。
    pub consent_token: Option<String>,
}

/// 创建审批时的入参。使用显式 operator/session，避免依赖全局环境变量。
#[derive(Debug, Clone)]
pub struct NewApproval<'a> {
    /// 工具名。
    pub tool: &'a str,
    /// 风险级别。
    pub risk: RiskLevel,
    /// 原始参数；内部会剔除审批字段与 null。
    pub args: Map<String, Value>,
    /// 面向人的摘要，不包含命令正文。
    pub summary: String,
    /// 关联 agent。
    pub agent_id: Option<String>,
    /// 危险操作的目标标识。
    pub target: Option<String>,
    /// 发起调用的操作员。
    pub operator: &'a str,
    /// MCP 会话 ID。
    pub session_id: &'a str,
    /// 有效期秒数；`None` 使用默认值，`Some(0)` 立即过期（测试用）。
    pub ttl_secs: Option<u64>,
    /// 审计客户端标识（例如 mcp / cli）。
    pub client: Option<&'a str>,
}

/// token 授权时要求完全一致的绑定字段。
#[derive(Debug, Clone)]
pub struct TokenBinding<'a> {
    /// 工具名。
    pub tool: &'a str,
    /// 规范化参数哈希。
    pub args_sha256: &'a str,
    /// 危险操作的目标标识（agent id 或 listener 名）；普通操作为 None。
    pub target: Option<&'a str>,
    /// 操作员。
    pub operator: &'a str,
    /// MCP 会话 ID。
    pub session_id: &'a str,
    /// 关联 agent。
    pub agent_id: Option<&'a str>,
}

/// 审批库追加事件。`record` 是事件发生后的完整快照，便于顺序回放。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredEvent {
    /// 事件名：created / approved / denied / executing / released / used / unknown。
    event: String,
    /// 审批主键。
    approval_id: String,
    /// 事件时间（Unix 秒）。
    ts_unix: i64,
    /// 事件后的记录快照。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record: Option<Approval>,
    /// 人类可读原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// 审计行。字段固定，绝不复制审批参数里的命令正文。
#[derive(Debug, Serialize)]
struct AuditEvent<'a> {
    /// 事件时间（RFC3339）。
    ts: String,
    /// 事件名。
    event: &'a str,
    /// 审批主键。
    approval_id: &'a str,
    /// 工具名。
    tool: &'a str,
    /// 风险级别。
    risk: &'a str,
    /// 关联 agent。
    agent_id: Option<&'a str>,
    /// 参数哈希。
    args_sha256: &'a str,
    /// 操作员。
    operator: &'a str,
    /// 决策或结果。
    decision: &'a str,
    /// 人类可读原因。
    reason: Option<&'a str>,
    /// 客户端标识（例如 mcp / cli）。
    client: Option<&'a str>,
}
/// 审批库句柄。所有方法都直接读写 JSONL，不持有长期内存状态。
#[derive(Debug, Clone)]
pub struct ApprovalStore {
    /// 审批库文件路径。
    path: PathBuf,
}

impl ApprovalStore {
    /// 用指定文件路径创建句柄。不会立即创建文件。
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 按环境变量解析路径，缺省使用用户数据目录。
    pub fn from_env() -> Result<Self, ToolError> {
        let path = match std::env::var(ENV_APPROVAL_STORE) {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
            _ => default_data_dir().join(DEFAULT_STORE_RELATIVE),
        };
        Ok(Self::new(path))
    }

    /// 当前审批库文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 在审批库独占锁内执行一次“读-改-写”。
    ///
    /// 用操作系统级文件锁而不是进程内 `Mutex`：MCP 进程与 `red-cell-cli` 是两个
    /// 独立进程。同一个 consent token 被并发使用时，必须只有一个执行者能从
    /// `Approved` 迁移到 `Executing`，否则一次性令牌会被用两次。
    fn with_write_lock<T>(
        &self,
        action: impl FnOnce() -> Result<T, ToolError>,
    ) -> Result<T, ToolError> {
        let lock_path = self.lock_path();
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| {
                ToolError::new(
                    ErrorCode::ServerError,
                    format!("创建审批库锁目录 {} 失败：{error}", parent.display()),
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|error| {
                ToolError::new(
                    ErrorCode::ServerError,
                    format!("打开审批库锁 {} 失败：{error}", lock_path.display()),
                )
            })?;
        // 阻塞式独占锁：持锁时间只有一次文件读 + 一次追加，不会拖慢交互。
        file.lock().map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("获取审批库锁 {} 失败：{error}", lock_path.display()),
            )
        })?;
        let result = action();
        if let Err(error) = file.unlock() {
            // 释放失败只会让锁延迟到句柄关闭，不影响本次结果。
            tracing::warn!(%error, path = %lock_path.display(), "释放审批库锁失败");
        }
        result
    }

    /// 锁文件路径：审批库文件名后追加 `.lock`。
    fn lock_path(&self) -> PathBuf {
        let mut name = self.path.file_name().map(|value| value.to_os_string()).unwrap_or_default();
        name.push(LOCK_FILE_SUFFIX);
        self.path.with_file_name(name)
    }

    /// 读取全部审批记录，按创建时间倒序分页。过期状态在读取时推导。
    pub fn list(&self, limit: usize) -> Result<Vec<Approval>, ToolError> {
        let mut records: Vec<Approval> = self.load_map()?.into_values().collect();
        let now = now_unix();
        for record in &mut records {
            *record = record.effective(now);
        }
        records.sort_by(|left, right| {
            right
                .created_unix
                .cmp(&left.created_unix)
                .then_with(|| right.approval_id.cmp(&left.approval_id))
        });
        records.truncate(limit.min(MAX_LIST_LIMIT));
        Ok(records)
    }

    /// 按主键读取一条审批记录，并按当前时间推导过期状态。
    pub fn get(&self, approval_id: &str) -> Result<Approval, ToolError> {
        self.raw_get(approval_id).map(|record| record.effective(now_unix()))
    }

    /// 读取原始快照，不做过期推导。内部状态迁移使用。
    fn raw_get(&self, approval_id: &str) -> Result<Approval, ToolError> {
        let mut records = self.load_map()?;
        records.remove(approval_id).ok_or_else(|| {
            ToolError::new(ErrorCode::NotFound, format!("审批记录 {approval_id} 不存在"))
        })
    }

    /// 回放 JSONL。坏行跳过并告警，避免一行损坏导致整个审批库不可用。
    fn load_map(&self) -> Result<HashMap<String, Approval>, ToolError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
            Err(error) => {
                return Err(ToolError::new(
                    ErrorCode::ServerError,
                    format!("读取审批库 {} 失败：{error}", self.path.display()),
                ));
            }
        };
        let mut records = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<StoredEvent>(trimmed) {
                Ok(event) => {
                    if let Some(record) = event.record {
                        records.insert(record.approval_id.clone(), record);
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        path = %self.path.display(),
                        line = index + 1,
                        %error,
                        "审批库存在无法解析的行，已跳过"
                    );
                }
            }
        }
        Ok(records)
    }

    /// 追加一条事件。所有状态迁移都必须通过这里落盘。
    fn append_event(
        &self,
        event: &str,
        record: &Approval,
        reason: Option<&str>,
    ) -> Result<(), ToolError> {
        let stored = StoredEvent {
            event: event.to_owned(),
            approval_id: record.approval_id.clone(),
            ts_unix: now_unix(),
            record: Some(record.clone()),
            reason: reason.map(str::to_owned),
        };
        self.append_json_line(&stored)
    }

    /// 追加一行 JSON。父目录不存在时自动创建。
    fn append_json_line<T: Serialize>(&self, value: &T) -> Result<(), ToolError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|error| {
                    ToolError::new(
                        ErrorCode::ServerError,
                        format!("创建审批库目录 {} 失败：{error}", parent.display()),
                    )
                })?;
            }
        }
        let encoded = serde_json::to_string(value).map_err(|error| {
            ToolError::new(ErrorCode::ServerError, format!("序列化审批事件失败：{error}"))
        })?;
        let mut file =
            OpenOptions::new().create(true).append(true).open(&self.path).map_err(|error| {
                ToolError::new(
                    ErrorCode::ServerError,
                    format!("打开审批库 {} 失败：{error}", self.path.display()),
                )
            })?;
        writeln!(file, "{encoded}").map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("写入审批库 {} 失败：{error}", self.path.display()),
            )
        })?;
        file.flush().map_err(|error| {
            ToolError::new(
                ErrorCode::ServerError,
                format!("刷新审批库 {} 失败：{error}", self.path.display()),
            )
        })
    }
}

/// 用户数据目录；解析失败时退回当前目录，保证服务仍能启动。
pub(crate) fn default_data_dir() -> PathBuf {
    dirs::data_dir().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
}

/// 读取操作员名：`RC_AI_OPERATOR` > `USERNAME` > `USER` > `operator`。
#[must_use]
pub fn operator_from_env() -> String {
    std::env::var(ENV_OPERATOR)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var("USERNAME").ok().filter(|value| !value.trim().is_empty()))
        .or_else(|| std::env::var("USER").ok().filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "operator".to_owned())
}

/// 下载目录：`RC_AI_DOWNLOAD_DIR` > 用户数据目录下的 `red-cell/ai/downloads`。
#[must_use]
pub fn download_dir_from_env() -> PathBuf {
    match std::env::var(ENV_DOWNLOAD_DIR) {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => default_data_dir().join(DEFAULT_DOWNLOAD_RELATIVE),
    }
}

/// 校验并归一化 TTL。`None` 使用默认值，`Some(0)` 是合法的立即过期。
pub fn normalize_ttl(ttl_secs: Option<u64>) -> Result<u64, ToolError> {
    let ttl = ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
    if ttl > MAX_TTL_SECS {
        return Err(ToolError::invalid_args(format!(
            "审批有效期最多 {MAX_TTL_SECS} 秒，收到 {ttl} 秒"
        )));
    }
    Ok(ttl)
}

/// 生成新的 MCP 会话 ID。进程启动时调用一次，后续所有审批共用。
#[must_use]
pub fn new_session_id() -> String {
    format!("mcp_{}", random_hex(SESSION_ID_RANDOM_BYTES))
}

/// 审批库写锁文件后缀：与审批库同目录，用来跨进程串行化“读状态 → 追加事件”。
const LOCK_FILE_SUFFIX: &str = ".lock";

impl ApprovalStore {
    /// 创建一条待审批记录。此函数**不会**执行任何写操作。
    pub fn create(&self, request: NewApproval<'_>) -> Result<Approval, ToolError> {
        if request.tool.trim().is_empty() {
            return Err(ToolError::invalid_args("工具名不能为空"));
        }
        if request.operator.trim().is_empty() {
            return Err(ToolError::invalid_args("操作员不能为空"));
        }
        if request.session_id.trim().is_empty() {
            return Err(ToolError::invalid_args("session_id 不能为空"));
        }
        if let Some(target) = &request.target {
            if target.trim().is_empty() {
                return Err(ToolError::invalid_args("target 不能为空字符串"));
            }
        }
        if request.risk == RiskLevel::Danger && request.target.is_none() {
            return Err(ToolError::invalid_args("高危操作必须提供 target，供批准时精确确认"));
        }

        let ttl = normalize_ttl(request.ttl_secs)?;
        let now = now_unix();
        let args = canonical_args(&request.args);
        let args_sha256 = args_sha256(&args);
        let record = Approval {
            approval_id: new_approval_id(),
            tool: request.tool.to_owned(),
            risk: request.risk,
            args_sha256,
            args,
            summary: request.summary,
            agent_id: request.agent_id,
            target: request.target,
            operator: request.operator.to_owned(),
            session_id: request.session_id.to_owned(),
            status: ApprovalStatus::Pending,
            created_unix: now,
            expires_unix: now.saturating_add(ttl as i64),
            decided_unix: None,
            used_unix: None,
            reason: None,
            consent_sha256: None,
        };

        self.append_event("created", &record, None)?;
        self.write_audit(&record, "created", "pending", None, request.client);
        Ok(record)
    }

    /// 人工批准或拒绝。批准时生成一次性 token，明文只在返回值里出现一次。
    ///
    /// 高危操作必须让 `confirm` 与记录里的 `target` 完全一致；否则直接
    /// 返回 `POLICY_DENIED`，不改变状态，也不签发 token。
    pub fn decide(
        &self,
        approval_id: &str,
        decision: Decision,
        operator: &str,
        confirm: Option<&str>,
        ttl_secs: Option<u64>,
        reason: Option<&str>,
        client: Option<&str>,
    ) -> Result<DecisionOutcome, ToolError> {
        // 两个操作员同时点“批准”时只能有一个拿到 token。
        self.with_write_lock(|| {
            self.decide_inner(approval_id, decision, operator, confirm, ttl_secs, reason, client)
        })
    }

    /// `decide` 的实际实现；调用者必须已持有审批库写锁。
    fn decide_inner(
        &self,
        approval_id: &str,
        decision: Decision,
        operator: &str,
        confirm: Option<&str>,
        ttl_secs: Option<u64>,
        reason: Option<&str>,
        client: Option<&str>,
    ) -> Result<DecisionOutcome, ToolError> {
        let now = now_unix();
        let record = self.raw_get(approval_id)?.effective(now);
        match record.status {
            ApprovalStatus::Pending => {}
            ApprovalStatus::Expired => {
                return Err(ToolError::new(
                    ErrorCode::ApprovalExpired,
                    format!("审批 {approval_id} 已过期，请重新发起"),
                ));
            }
            other => {
                return Err(ToolError::new(
                    ErrorCode::ApprovalDenied,
                    format!("审批 {approval_id} 当前状态为 {}，不能再决策", other.as_str()),
                ));
            }
        }
        if record.operator != operator {
            return Err(ToolError::new(
                ErrorCode::ApprovalDenied,
                format!(
                    "审批 {approval_id} 属于操作员 {}，当前操作员 {operator} 无权决策",
                    record.operator
                ),
            ));
        }

        match decision {
            Decision::Deny => {
                let reason = reason
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| ToolError::invalid_args("拒绝审批必须提供 --reason"))?;
                let mut denied = record;
                denied.status = ApprovalStatus::Denied;
                denied.decided_unix = Some(now);
                denied.reason = Some(reason.to_owned());
                self.append_event("denied", &denied, Some(reason))?;
                self.write_audit(&denied, "denied", "denied", Some(reason), client);
                Ok(DecisionOutcome { approval: denied, consent_token: None })
            }
            Decision::Approve => {
                if record.risk == RiskLevel::Danger {
                    let target = record.target.as_deref().ok_or_else(|| {
                        ToolError::new(
                            ErrorCode::PolicyDenied,
                            "高危审批记录缺少 target，拒绝签发 token",
                        )
                    })?;
                    if confirm != Some(target) {
                        return Err(ToolError::new(
                            ErrorCode::PolicyDenied,
                            format!(
                                "高危操作必须在批准时用 --confirm 精确输入目标 {target}，当前不匹配"
                            ),
                        ));
                    }
                }
                let ttl = normalize_ttl(ttl_secs)?;
                let token = new_consent_token();
                let token_hash = sha256_hex(token.as_bytes());
                let mut approved = record;
                approved.status = ApprovalStatus::Approved;
                approved.decided_unix = Some(now);
                approved.expires_unix = now.saturating_add(ttl as i64);
                approved.consent_sha256 = Some(token_hash);
                approved.reason = reason.map(str::to_owned);
                self.append_event("approved", &approved, reason)?;
                self.write_audit(&approved, "approved", "approved", reason, client);
                Ok(DecisionOutcome { approval: approved, consent_token: Some(token) })
            }
        }
    }
}

impl ApprovalStore {
    /// 校验一次性 token 与全部绑定字段，通过后把状态推进到 `Executing`。
    ///
    /// 调用方必须在**真正发出写请求之前**调用本函数；执行成功再调用
    /// [`ApprovalStore::mark_used`]，确定没有发出请求则调用
    /// [`ApprovalStore::release`]，可能已发出但结果未知则调用
    /// [`ApprovalStore::mark_unknown`]。
    pub fn authorize_token(
        &self,
        approval_id: &str,
        token: &str,
        binding: &TokenBinding<'_>,
    ) -> Result<Approval, ToolError> {
        // 并发两次使用同一 token：锁内只有第一个请求能看到 `Approved`。
        self.with_write_lock(|| self.authorize_token_inner(approval_id, token, binding))
    }

    /// `authorize_token` 的实际实现；调用者必须已持有审批库写锁。
    fn authorize_token_inner(
        &self,
        approval_id: &str,
        token: &str,
        binding: &TokenBinding<'_>,
    ) -> Result<Approval, ToolError> {
        let now = now_unix();
        let record = self.raw_get(approval_id)?.effective(now);
        if record.status == ApprovalStatus::Expired {
            return Err(ToolError::new(
                ErrorCode::ApprovalExpired,
                format!("审批 {approval_id} 已过期，请重新发起"),
            ));
        }
        if record.status != ApprovalStatus::Approved {
            return Err(ToolError::new(
                ErrorCode::ApprovalDenied,
                format!("审批 {approval_id} 当前状态为 {}，不能授权执行", record.status.as_str()),
            ));
        }
        let stored = record.consent_sha256.as_deref().ok_or_else(|| {
            ToolError::new(ErrorCode::ApprovalDenied, "审批记录缺少 token 摘要，拒绝执行")
        })?;
        let provided = sha256_hex(token.trim().as_bytes());
        if token.trim().is_empty() || !constant_time_eq(stored.as_bytes(), provided.as_bytes()) {
            self.write_audit(
                &record,
                "authorize_denied",
                "denied",
                Some("consent token 不匹配"),
                Some("mcp"),
            );
            return Err(ToolError::new(ErrorCode::ApprovalDenied, "consent_token 不匹配"));
        }

        let mismatch = if record.tool != binding.tool {
            Some(format!("工具不匹配：审批为 {}，请求为 {}", record.tool, binding.tool))
        } else if record.args_sha256 != binding.args_sha256 {
            Some("参数哈希不匹配，不能用审批过的 token 调换参数".to_owned())
        } else if record.target.as_deref() != binding.target {
            Some(format!("目标不匹配：审批为 {:?}，请求为 {:?}", record.target, binding.target))
        } else if record.operator != binding.operator {
            Some("操作员不匹配".to_owned())
        } else if record.session_id != binding.session_id {
            Some("MCP 会话不匹配".to_owned())
        } else if record.agent_id.as_deref() != binding.agent_id {
            Some("agent 绑定不匹配".to_owned())
        } else {
            None
        };
        if let Some(reason) = mismatch {
            self.write_audit(&record, "authorize_denied", "denied", Some(&reason), Some("mcp"));
            return Err(ToolError::new(ErrorCode::ApprovalDenied, reason));
        }

        let mut executing = record;
        executing.status = ApprovalStatus::Executing;
        self.append_event("executing", &executing, None)?;
        self.write_audit(&executing, "executing", "executing", None, Some("mcp"));
        Ok(executing)
    }

    /// 标记执行成功。token 从此不可重放。
    pub fn mark_used(&self, approval_id: &str) -> Result<Approval, ToolError> {
        self.with_write_lock(|| self.mark_used_inner(approval_id))
    }

    /// `mark_used` 的实际实现；调用者必须已持有审批库写锁。
    fn mark_used_inner(&self, approval_id: &str) -> Result<Approval, ToolError> {
        let mut record = self.raw_get(approval_id)?;
        if record.status != ApprovalStatus::Executing {
            return Err(ToolError::new(
                ErrorCode::ApprovalDenied,
                format!("审批 {approval_id} 不在执行中，不能标记成功"),
            ));
        }
        record.status = ApprovalStatus::Used;
        record.used_unix = Some(now_unix());
        self.append_event("used", &record, None)?;
        self.write_audit(&record, "used", "used", None, Some("mcp"));
        Ok(record)
    }

    /// 执行前失败时释放：`Executing -> Approved`，token 仍然有效。
    pub fn release(&self, approval_id: &str) -> Result<Approval, ToolError> {
        self.with_write_lock(|| self.release_inner(approval_id))
    }

    /// `release` 的实际实现；调用者必须已持有审批库写锁。
    fn release_inner(&self, approval_id: &str) -> Result<Approval, ToolError> {
        let mut record = self.raw_get(approval_id)?;
        if record.status != ApprovalStatus::Executing {
            return Err(ToolError::new(
                ErrorCode::ApprovalDenied,
                format!("审批 {approval_id} 不在执行中，不能释放"),
            ));
        }
        record.status = ApprovalStatus::Approved;
        self.append_event("released", &record, None)?;
        self.write_audit(&record, "released", "approved", None, Some("mcp"));
        Ok(record)
    }

    /// 请求可能已经发出但结果未知：标记 `Unknown`，禁止自动重放。
    pub fn mark_unknown(&self, approval_id: &str) -> Result<Approval, ToolError> {
        self.with_write_lock(|| self.mark_unknown_inner(approval_id))
    }

    /// `mark_unknown` 的实际实现；调用者必须已持有审批库写锁。
    fn mark_unknown_inner(&self, approval_id: &str) -> Result<Approval, ToolError> {
        let mut record = self.raw_get(approval_id)?;
        if record.status != ApprovalStatus::Executing {
            return Err(ToolError::new(
                ErrorCode::ApprovalDenied,
                format!("审批 {approval_id} 不在执行中，不能标记未知"),
            ));
        }
        record.status = ApprovalStatus::Unknown;
        self.append_event("unknown", &record, Some("执行结果未知"))?;
        self.write_audit(&record, "unknown", "unknown", Some("执行结果未知"), Some("mcp"));
        Ok(record)
    }

    /// 写审计行。审计失败只告警，不影响审批主流程，避免因为日志盘满
    /// 把已经批准的操作卡死；审批库本身仍保留完整快照。
    fn write_audit(
        &self,
        record: &Approval,
        event: &str,
        decision: &str,
        reason: Option<&str>,
        client: Option<&str>,
    ) {
        let row = AuditEvent {
            ts: format_rfc3339(now_unix()),
            event,
            approval_id: &record.approval_id,
            tool: &record.tool,
            risk: record.risk.as_str(),
            agent_id: record.agent_id.as_deref(),
            args_sha256: &record.args_sha256,
            operator: &record.operator,
            decision,
            reason,
            client,
        };
        let dir = self.path.parent().unwrap_or_else(|| Path::new(".")).join(AUDIT_DIR_RELATIVE);
        if let Err(error) = fs::create_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), %error, "创建 AI 审计目录失败");
            return;
        }
        let file_path = dir.join(format!("{AUDIT_FILE_PREFIX}{}.jsonl", audit_date(now_unix())));
        let encoded = match serde_json::to_string(&row) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(%error, "序列化 AI 审计事件失败");
                return;
            }
        };
        let result =
            OpenOptions::new().create(true).append(true).open(&file_path).and_then(|mut file| {
                writeln!(file, "{encoded}")?;
                file.flush()
            });
        if let Err(error) = result {
            tracing::warn!(path = %file_path.display(), %error, "写入 AI 审计事件失败");
        }
    }
}

/// 递归剔除审批字段与对象里的 null，并按键名排序。
///
/// `consent_token` 与 `approval_id` 不参与哈希：模型第一次调用没有它们，
/// 重试时多出它们，参数哈希必须保持不变。
#[must_use]
pub fn canonical_args(args: &Map<String, Value>) -> Map<String, Value> {
    let mut keys: Vec<&String> = args.keys().collect();
    keys.sort_unstable();
    let mut canonical = Map::new();
    for key in keys {
        if key == CONSENT_TOKEN_FIELD || key == APPROVAL_ID_FIELD {
            continue;
        }
        if let Some(value) = canonical_value(&args[key]) {
            canonical.insert(key.clone(), value);
        }
    }
    canonical
}

/// 规范化单个值：对象递归排序并删 null，数组保持顺序。
fn canonical_value(value: &Value) -> Option<Value> {
    match value {
        Value::Null => None,
        Value::Object(map) => Some(Value::Object(canonical_args(map))),
        Value::Array(items) => {
            Some(Value::Array(items.iter().filter_map(canonical_value).collect()))
        }
        other => Some(other.clone()),
    }
}

/// 对规范化参数求 SHA-256 十六进制摘要。
#[must_use]
pub fn args_sha256(args: &Map<String, Value>) -> String {
    let value = Value::Object(args.clone());
    match serde_json::to_vec(&value) {
        Ok(bytes) => sha256_hex(&bytes),
        Err(_) => sha256_hex(b"{}"),
    }
}

/// 当前 Unix 秒。
#[must_use]
pub fn now_unix() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Unix 秒转 RFC3339。转换失败时退回十进制秒数。
#[must_use]
pub fn format_rfc3339(unix_secs: i64) -> String {
    OffsetDateTime::from_unix_timestamp(unix_secs)
        .ok()
        .and_then(|time| time.format(&Rfc3339).ok())
        .unwrap_or_else(|| unix_secs.to_string())
}

/// 生成 `apr_` 前缀的随机主键。
fn new_approval_id() -> String {
    format!("apr_{}", random_hex(APPROVAL_ID_RANDOM_BYTES))
}

/// 生成 URL-safe、无填充的 256 位 token。
fn new_consent_token() -> String {
    let mut bytes = [0_u8; CONSENT_TOKEN_RANDOM_BYTES];
    if getrandom::fill(&mut bytes).is_err() {
        // getrandom 失败极罕见；退回时间与进程 ID 混合，仍保证不可预测性
        // 不是本模块的安全边界，因此记录告警并继续。
        tracing::warn!("getrandom 失败，consent token 使用降级随机源");
        let fallback = format!("{}:{}", now_unix(), std::process::id());
        return URL_SAFE_NO_PAD.encode(fallback.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

/// 生成指定字节数的十六进制字符串。
pub(crate) fn random_hex(bytes_len: usize) -> String {
    let mut bytes = vec![0_u8; bytes_len];
    if getrandom::fill(&mut bytes).is_err() {
        tracing::warn!("getrandom 失败，本地随机 ID 使用降级随机源");
        let fallback = format!("{}:{}:{}", now_unix(), std::process::id(), bytes_len);
        return sha256_hex(fallback.as_bytes());
    }
    let mut out = String::with_capacity(bytes_len.saturating_mul(2));
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// SHA-256 十六进制摘要。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 恒定时比较两个等长字节串，避免按字节提前返回泄露 token 摘要。
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

/// 审计文件名里的日期：UTC 的 `YYYYMMDD`。
fn audit_date(unix_secs: i64) -> String {
    let time = OffsetDateTime::from_unix_timestamp(unix_secs).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!("{:04}{:02}{:02}", time.year(), u8::from(time.month()), time.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// 测试用工具名。
    const TOOL: &str = "agent_exec";
    /// 测试用操作员。
    const OPERATOR: &str = "alice";
    /// 测试用 MCP 会话。
    const SESSION: &str = "mcp_test";
    /// 测试用 agent。
    const AGENT: &str = "1f";

    /// 建一个隔离的审批库，`TempDir` 必须一起返回，否则目录会被提前删掉。
    fn store() -> (TempDir, ApprovalStore) {
        let dir = TempDir::new().expect("创建临时目录");
        let store = ApprovalStore::new(dir.path().join("approvals.jsonl"));
        (dir, store)
    }

    /// 创建一条待审批记录。
    fn pending(store: &ApprovalStore, risk: RiskLevel, target: Option<&str>) -> Approval {
        let mut args = Map::new();
        args.insert("agent_id".to_owned(), json!(AGENT));
        args.insert("command".to_owned(), json!("whoami"));
        store
            .create(NewApproval {
                tool: TOOL,
                risk,
                args,
                summary: "测试摘要".to_owned(),
                agent_id: Some(AGENT.to_owned()),
                target: target.map(str::to_owned),
                operator: OPERATOR,
                session_id: SESSION,
                ttl_secs: None,
                client: Some("test"),
            })
            .expect("创建审批")
    }

    /// 创建并批准一条记录，返回记录与一次性 token。
    fn approved(store: &ApprovalStore) -> (Approval, String) {
        let record = pending(store, RiskLevel::Confirm, None);
        let outcome = store
            .decide(
                &record.approval_id,
                Decision::Approve,
                OPERATOR,
                None,
                None,
                None,
                Some("test"),
            )
            .expect("批准");
        let token = outcome.consent_token.expect("批准必须返回 token");
        (record, token)
    }

    #[test]
    fn canonical_args_is_order_independent_and_drops_approval_fields() {
        let left =
            json!({"command": "whoami", "agent_id": AGENT}).as_object().cloned().expect("对象");
        let right = json!({
            "agent_id": AGENT,
            "approval_id": "abc",
            "consent_token": "tok",
            "command": "whoami",
            "empty": null,
        })
        .as_object()
        .cloned()
        .expect("对象");

        let canonical = canonical_args(&right);
        assert_eq!(canonical.len(), 2);
        assert!(!canonical.contains_key(APPROVAL_ID_FIELD));
        assert!(!canonical.contains_key(CONSENT_TOKEN_FIELD));
        assert_eq!(args_sha256(&canonical_args(&left)), args_sha256(&canonical));
    }

    #[test]
    fn default_ttl_is_two_minutes() {
        let (_dir, store) = store();
        let record = pending(&store, RiskLevel::Confirm, None);
        assert_eq!(record.expires_unix - record.created_unix, DEFAULT_TTL_SECS as i64);
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Pending);
    }

    #[test]
    fn approved_record_can_authorize_with_matching_binding() {
        let (_dir, store) = store();
        let (record, token) = approved(&store);
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            operator: OPERATOR,
            session_id: SESSION,
            target: None,
            agent_id: Some(AGENT),
        };
        let executing = store.authorize_token(&record.approval_id, &token, &binding).unwrap();
        assert_eq!(executing.status, ApprovalStatus::Executing);
    }

    #[test]
    fn authorize_rejects_every_binding_mismatch() {
        let (_dir, store) = store();
        let cases: [(&str, &str, &str, Option<&str>); 5] = [
            // 工具名不同
            ("file_upload", "", "", Some(AGENT)),
            // 参数哈希不同
            (TOOL, "deadbeef", "", Some(AGENT)),
            // 操作员不同
            (TOOL, "", "bob", Some(AGENT)),
            // 会话不同
            (TOOL, "", "", Some(AGENT)),
            // agent 不同
            (TOOL, "", "", Some("2f")),
        ];
        for (index, (tool, hash, operator, agent)) in cases.into_iter().enumerate() {
            let (record, token) = approved(&store);
            let args_sha = if hash.is_empty() { record.args_sha256.as_str() } else { hash };
            // 第 4 个用例只改会话，第 2、3、5 个用例会话与操作员保持原值。
            let operator = if operator.is_empty() { OPERATOR } else { operator };
            let session = if index == 3 { "mcp_other" } else { SESSION };
            let binding = TokenBinding {
                tool,
                args_sha256: args_sha,
                operator,
                session_id: session,
                target: None,
                agent_id: agent,
            };
            let error = store.authorize_token(&record.approval_id, &token, &binding).unwrap_err();
            assert_eq!(error.code, ErrorCode::ApprovalDenied, "第 {index} 个不匹配用例应当被拒绝");
        }
    }

    #[test]
    fn used_token_cannot_be_replayed() {
        let (_dir, store) = store();
        let (record, token) = approved(&store);
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            operator: OPERATOR,
            session_id: SESSION,
            target: None,
            agent_id: Some(AGENT),
        };
        store.authorize_token(&record.approval_id, &token, &binding).unwrap();
        store.mark_used(&record.approval_id).unwrap();
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Used);

        let error = store.authorize_token(&record.approval_id, &token, &binding).unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalDenied);
    }

    #[test]
    fn concurrent_use_of_one_token_has_exactly_one_winner() {
        let (dir, store) = store();
        let (record, token) = approved(&store);
        let path = dir.path().join("approvals.jsonl");

        // 每个线程用自己的 store 句柄，模拟 MCP 与 `red-cell-cli` 各自持有同一份文件。
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            let approval_id = record.approval_id.clone();
            let token = token.clone();
            let args_sha256 = record.args_sha256.clone();
            handles.push(std::thread::spawn(move || {
                let store = ApprovalStore::new(path);
                barrier.wait();
                let binding = TokenBinding {
                    tool: TOOL,
                    args_sha256: &args_sha256,
                    operator: OPERATOR,
                    session_id: SESSION,
                    target: None,
                    agent_id: Some(AGENT),
                };
                store
                    .authorize_token(&approval_id, &token, &binding)
                    .map(|_| ())
                    .map_err(|error| error.code)
            }));
        }

        let outcomes: Vec<Result<(), ErrorCode>> =
            handles.into_iter().map(|handle| handle.join().expect("线程不应 panic")).collect();
        let winners = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(winners, 1, "同一 token 并发使用只能有一个赢家：{outcomes:?}");
        for outcome in &outcomes {
            if let Err(code) = outcome {
                assert_eq!(*code, ErrorCode::ApprovalDenied, "输家必须是 APPROVAL_DENIED");
            }
        }
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Executing);
    }

    #[test]
    fn unknown_approval_id_is_not_found() {
        // 模型伪造 approval_id：既不是策略拒绝，也不是过期，必须报“不存在”。
        let (_dir, store) = store();
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: "deadbeef",
            operator: OPERATOR,
            session_id: SESSION,
            target: None,
            agent_id: Some(AGENT),
        };
        let error =
            store.authorize_token("not-a-real-approval", "not-a-real-token", &binding).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn zero_ttl_expires_immediately() {
        let (_dir, store) = store();
        let mut args = Map::new();
        args.insert("command".to_owned(), json!("whoami"));
        let record = store
            .create(NewApproval {
                tool: TOOL,
                risk: RiskLevel::Confirm,
                args,
                summary: "立即过期".to_owned(),
                agent_id: Some(AGENT.to_owned()),
                target: None,
                operator: OPERATOR,
                session_id: SESSION,
                ttl_secs: Some(0),
                client: Some("test"),
            })
            .unwrap();
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Expired);
        let error = store
            .decide(&record.approval_id, Decision::Approve, OPERATOR, None, None, None, None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalExpired);
    }

    #[test]
    fn danger_requires_exact_confirm_target() {
        let (_dir, store) = store();
        let record = pending(&store, RiskLevel::Danger, Some(AGENT));

        let error = store
            .decide(&record.approval_id, Decision::Approve, OPERATOR, None, None, None, None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);

        let error = store
            .decide(&record.approval_id, Decision::Approve, OPERATOR, Some("2f"), None, None, None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);

        // 两次失败都不能改状态，也不能留下 token。
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Pending);

        let outcome = store
            .decide(&record.approval_id, Decision::Approve, OPERATOR, Some(AGENT), None, None, None)
            .unwrap();
        assert!(outcome.consent_token.is_some());
        assert_eq!(outcome.approval.status, ApprovalStatus::Approved);
    }

    #[test]
    fn deny_requires_and_records_reason() {
        let (_dir, store) = store();
        let record = pending(&store, RiskLevel::Confirm, None);

        let error = store
            .decide(&record.approval_id, Decision::Deny, OPERATOR, None, None, None, None)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);

        let outcome = store
            .decide(
                &record.approval_id,
                Decision::Deny,
                OPERATOR,
                None,
                None,
                Some("  不允许  "),
                Some("cli"),
            )
            .unwrap();
        assert!(outcome.consent_token.is_none());
        assert_eq!(outcome.approval.status, ApprovalStatus::Denied);
        let stored = store.get(&record.approval_id).unwrap();
        assert_eq!(stored.status, ApprovalStatus::Denied);
        assert_eq!(stored.reason.as_deref(), Some("不允许"));
    }

    #[test]
    fn release_allows_retry_before_the_request_went_out() {
        let (_dir, store) = store();
        let (record, token) = approved(&store);
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            operator: OPERATOR,
            session_id: SESSION,
            target: None,
            agent_id: Some(AGENT),
        };
        store.authorize_token(&record.approval_id, &token, &binding).unwrap();
        store.release(&record.approval_id).unwrap();
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Approved);
        store.authorize_token(&record.approval_id, &token, &binding).unwrap();
    }

    #[test]
    fn forged_token_is_rejected() {
        let (_dir, store) = store();
        let (record, _token) = approved(&store);
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            operator: OPERATOR,
            session_id: SESSION,
            target: None,
            agent_id: Some(AGENT),
        };
        let error = store.authorize_token(&record.approval_id, "deadbeef", &binding).unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalDenied);
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Approved);
    }

    #[test]
    fn audit_file_never_contains_the_command_body() {
        let (dir, store) = store();
        let _record = pending(&store, RiskLevel::Confirm, None);

        let audit_dir = dir.path().join(AUDIT_DIR_RELATIVE);
        let mut seen = 0;
        for entry in fs::read_dir(&audit_dir).expect("审计目录必须存在") {
            let path = entry.unwrap().path();
            let text = fs::read_to_string(&path).unwrap();
            assert!(!text.contains("whoami"), "审计文件 {} 不能出现命令正文", path.display());
            seen += 1;
        }
        assert!(seen > 0, "创建审批应当至少写一行审计");
    }

    #[test]
    fn expired_approved_token_cannot_authorize() {
        let (_dir, store) = store();
        let record = pending(&store, RiskLevel::Confirm, None);
        let outcome = store
            .decide(
                &record.approval_id,
                Decision::Approve,
                OPERATOR,
                None,
                Some(0),
                None,
                Some("test"),
            )
            .expect("批准并立即过期");
        let token = outcome.consent_token.expect("批准必须返回 token");

        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            target: None,
            operator: OPERATOR,
            session_id: SESSION,
            agent_id: Some(AGENT),
        };
        let error = store.authorize_token(&record.approval_id, &token, &binding).unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalExpired);
    }

    #[test]
    fn target_mismatch_is_rejected_even_when_args_and_agent_match() {
        let (_dir, store) = store();
        let record = pending(&store, RiskLevel::Danger, Some("listener-a"));
        let outcome = store
            .decide(
                &record.approval_id,
                Decision::Approve,
                OPERATOR,
                Some("listener-a"),
                None,
                None,
                Some("test"),
            )
            .expect("批准高危操作");
        let token = outcome.consent_token.expect("批准必须返回 token");

        // 参数哈希与 agent 都一致，只把目标换成另一个 listener。
        let binding = TokenBinding {
            tool: TOOL,
            args_sha256: &record.args_sha256,
            target: Some("listener-b"),
            operator: OPERATOR,
            session_id: SESSION,
            agent_id: Some(AGENT),
        };
        let error = store.authorize_token(&record.approval_id, &token, &binding).unwrap_err();
        assert_eq!(error.code, ErrorCode::ApprovalDenied);
        assert!(error.message.contains("目标不匹配"), "实际错误：{}", error.message);
        // 拒绝后 token 仍未被消耗，审批保持 approved，可带正确目标重试。
        assert_eq!(store.get(&record.approval_id).unwrap().status, ApprovalStatus::Approved);
    }

    #[test]
    fn audit_records_tool_hash_decision_operator_and_time() {
        let (dir, store) = store();
        let record = pending(&store, RiskLevel::Confirm, None);
        store
            .decide(
                &record.approval_id,
                Decision::Deny,
                OPERATOR,
                None,
                None,
                Some("不需要"),
                Some("cli"),
            )
            .expect("拒绝审批");

        let mut rows = Vec::new();
        for entry in fs::read_dir(dir.path().join(AUDIT_DIR_RELATIVE)).expect("审计目录必须存在")
        {
            let path = entry.expect("目录项").path();
            let text = fs::read_to_string(&path).expect("读取审计文件");
            for line in text.lines() {
                rows.push(serde_json::from_str::<Value>(line).expect("审计行必须是 JSON"));
            }
        }

        let denied = rows
            .iter()
            .find(|row| row["event"].as_str() == Some("denied"))
            .expect("拒绝路径必须写审计");
        assert_eq!(denied["tool"].as_str(), Some(TOOL));
        assert_eq!(denied["args_sha256"].as_str(), Some(record.args_sha256.as_str()));
        assert_eq!(denied["decision"].as_str(), Some("denied"));
        assert_eq!(denied["operator"].as_str(), Some(OPERATOR));
        assert_eq!(denied["client"].as_str(), Some("cli"));
        let ts = denied["ts"].as_str().expect("审计必须带时间");
        assert!(ts.contains('T') && ts.ends_with('Z'), "时间必须是 RFC3339 UTC：{ts}");
    }
}
