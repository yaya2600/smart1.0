//! 工具集：定义、参数校验、调用分发与统一返回信封。
//!
//! 工具分两层：
//! - **只读工具**（`read`）：只查看，不改变 teamserver 状态，可直接执行；
//! - **写工具**（`confirm` / `danger`）：第一次调用只创建人工审批并返回
//!   `APPROVAL_REQUIRED`，必须由人在本机 `red-cell-cli ai approvals` 批准，
//!   之后带一次性 `consent_token` 与 `approval_id` 原样重试才会真正执行。
//!
//! 写工具的 token 绑定工具名、规范化参数哈希、操作员、MCP 会话与 agent，
//! 任何一项不一致都拒绝执行；执行成功即作废，不能重放。

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use red_cell_common::demon::{
    COMMAND_PROC_CREATE_ID, COMMAND_SCREENSHOT_ID, format_proc_create_args,
};
use serde_json::{Map, Value, json};
use tokio::time::sleep;

use crate::approval::{
    APPROVAL_ID_FIELD, ApprovalStore, CONSENT_TOKEN_FIELD, NewApproval, TokenBinding, args_sha256,
    canonical_args, format_rfc3339,
};
use crate::call_log::CallLogStore;
use crate::client::TeamserverClient;
use crate::command_risk::{self, CommandAssessment, RiskSeverity};
use crate::error::{ErrorCode, ToolError};
use crate::glob::{self, GlobError};
use crate::line_range::MAX_SELECTOR_CHARS as MAX_LINE_SELECTOR_CHARS;
use crate::permission_rules::{RuleSet, Verdict};
use crate::policy::{self, RiskLevel};
use crate::result::{INLINE_MAX_BYTES, MAX_PAGE_BYTES, ReadMode, ResultStore};
use crate::workspace::{self, PathViolation};

/// 工具名：teamserver 健康状态 + 当前操作员。
pub const TOOL_SMARTLINK_STATUS: &str = "smartlink_status";
/// 工具名：列出 agent 会话。
pub const TOOL_AGENT_LIST: &str = "agent_list";
/// 工具名：查看单个 agent 详情。
pub const TOOL_AGENT_SHOW: &str = "agent_show";
/// 工具名：读取 agent 的持久化输出。
pub const TOOL_AGENT_OUTPUT: &str = "agent_output";
/// 工具名：查询审计日志。
pub const TOOL_AUDIT_LIST: &str = "audit_list";
/// 工具名：查看单条审批记录的当前状态（只读本地审批库）。
pub const TOOL_APPROVAL_STATUS: &str = "approval_status";
/// 工具名：按句柄分页读取外置结果（只读本地结果库）。
pub const TOOL_RESULT_READ: &str = "result_read";
/// 工具名：在 agent 上执行命令（需人工审批）。
pub const TOOL_AGENT_EXEC: &str = "agent_exec";
/// 工具名：把本机文件上传到 agent（需人工审批）。
pub const TOOL_FILE_UPLOAD: &str = "file_upload";
/// 工具名：从 agent 下载文件到本机（需人工审批）。
pub const TOOL_FILE_DOWNLOAD: &str = "file_download";
/// 工具名：抓取 agent 屏幕截图（需人工审批）。
pub const TOOL_SCREENSHOT: &str = "screenshot";
/// 工具名：注销并终止 agent（高危，需人工审批）。
pub const TOOL_AGENT_KILL: &str = "agent_kill";
/// 工具名：启动或停止监听器（需人工审批）。
pub const TOOL_LISTENER_CONTROL: &str = "listener_control";

/// 列表类工具的默认返回条数。
pub const DEFAULT_PAGE_LIMIT: u64 = 50;
/// `agent_output` 的默认返回条数：输出条目通常比 agent 列表更长，给宽一点。
pub const DEFAULT_OUTPUT_LIMIT: u64 = 100;
/// 单页最大返回条数，与 teamserver 审计接口的上限（500）保持一致。
pub const MAX_PAGE_LIMIT: u64 = 500;
/// `offset` 上限：防止模型传入天文数字，让服务端做无意义的跳过。
pub const MAX_OFFSET: u64 = 1_000_000;
/// `since` 游标上限：teamserver 用 `i64` 存储输出行号。
pub const MAX_SINCE: u64 = i64::MAX as u64;
/// 单次上传的最大字节数：32 MiB。base64 后约 43 MiB，仍在单请求合理范围内。
pub const MAX_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;
/// 上传源 glob 命中多个文件时，错误消息里最多列出的候选路径数。
const GLOB_CANDIDATE_HINTS: usize = 5;
/// 单条命令的最大字符数，避免把整段脚本硬塞进一次任务。
pub const MAX_COMMAND_CHARS: usize = 8192;
/// `agent_exec --wait` 的默认等待秒数。
pub const DEFAULT_TASK_TIMEOUT_SECS: u64 = 60;
/// 任务等待上限：10 分钟。
pub const MAX_TASK_TIMEOUT_SECS: u64 = 600;
/// 文件下载默认等待秒数。
pub const DEFAULT_TRANSFER_TIMEOUT_SECS: u64 = 120;
/// 轮询间隔（毫秒）：500ms 足以跟上 agent 的默认回连节奏，又不至于打满 CPU。
const POLL_INTERVAL_MS: u64 = 500;
/// 审计里的客户端标识。
const CLIENT_MCP: &str = "mcp";
/// 审批摘要里“没有任何风险信号”的占位词；与严重度字符串保持同一位置。
const SUMMARY_NONE: &str = "none";

/// 命中即视为高危的命令片段（小写子串匹配）。
///
/// 只是“升级到 danger”的启发式，不是安全边界：真正的边界是人工审批。
const DANGEROUS_COMMAND_PATTERNS: &[&str] = &[
    "rm -rf /",
    "del /f",
    "del /q",
    "format ",
    "shutdown",
    "reboot",
    "vssadmin delete",
    "bcdedit",
    "wevtutil cl",
    "schtasks /delete",
    "reg delete",
];

/// 单个工具的静态元数据。
#[derive(Debug, Clone)]
pub struct ToolDefinition {
    /// 工具名，MCP `tools/list` 的 `name`。
    pub name: &'static str,
    /// 面向模型的说明。只读工具以「只读」开头；写工具必须写明需要人工审批。
    pub description: &'static str,
    /// 入参 JSON Schema。`additionalProperties: false` 表示不接受透传参数。
    pub input_schema: Value,
}

/// 工具执行后的分页元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    /// 本次工具调用耗时，单位毫秒。
    pub duration_ms: u64,
    /// 是否因为分页上限而截断了结果。
    pub truncated: bool,
    /// 下一页的游标；没有更多数据时为 `None`。
    pub next_cursor: Option<String>,
}

/// 工具返回的二进制图片（截图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolImage {
    /// 原始图片字节。
    pub data: Vec<u8>,
    /// MIME 类型，例如 `image/png` 或 `image/bmp`。
    pub mime_type: String,
}

/// 一次成功的工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSuccess {
    /// 工具自己的业务数据，直接放进信封的 `data`。
    pub data: Value,
    /// 分页与耗时信息。
    pub meta: ToolMeta,
    /// 图片内容；只有截图工具会填。图片字节不进 JSON 信封。
    pub image: Option<ToolImage>,
}

/// 内部使用：不含耗时的结果，耗时由 [`call_tool`] 统一补上。
struct ToolData {
    /// 业务数据。
    data: Value,
    /// 是否被截断。
    truncated: bool,
    /// 下一页游标。
    next_cursor: Option<String>,
    /// 图片内容。
    image: Option<ToolImage>,
}

impl ToolData {
    /// 单条结果，没有分页概念。
    fn plain(data: Value) -> Self {
        Self { data, truncated: false, next_cursor: None, image: None }
    }

    /// 附带图片的结果。
    fn with_image(data: Value, image: ToolImage) -> Self {
        Self { data, truncated: false, next_cursor: None, image: Some(image) }
    }
}

/// 写工具执行结果：区分「肯定没发出去」与「可能已经产生副作用」。
struct WriteOutcome {
    /// 执行结果。
    result: Result<ToolData, ToolError>,
    /// 变更请求是否已经发给 teamserver。
    dispatched: bool,
}

/// 第一次写请求失败时的保守分类：只有服务端明确拒绝（4xx）才算没发出去。
fn first_call_failed(error: ToolError) -> WriteOutcome {
    let dispatched = matches!(
        error.code,
        ErrorCode::Unreachable
            | ErrorCode::Timeout
            | ErrorCode::ServerError
            | ErrorCode::RateLimited
    );
    WriteOutcome { result: Err(error), dispatched }
}

/// 调用写工具所需的上下文。
pub struct ToolContext<'a> {
    /// teamserver REST 客户端。
    pub client: &'a TeamserverClient,
    /// 本地审批库。
    pub approvals: &'a ApprovalStore,
    /// 工具结果外置库：大输出落盘，按句柄分页回读。
    pub results: &'a ResultStore,
    /// 当前操作员名。
    pub operator: &'a str,
    /// MCP 进程会话 ID。
    pub session_id: &'a str,
    /// 本机工具调用记录库；MCP 层在每次调用后追加一行元数据。
    pub calls: &'a CallLogStore,
    /// 下载目录；进程启动时按环境变量解析一次，测试可注入临时目录。
    pub download_dir: &'a Path,
    /// 工作区根目录；`None` 表示根目录不可用，`file_upload` 必须拒绝读取本地文件。
    ///
    /// 传入前必须已 canonicalize，否则符号链接边界判断可能失真。
    pub workspace_root: Option<&'a Path>,
    /// 权限规则表；`None` 表示没有配置规则。
    ///
    /// 当前只执行拒绝语义：命中 `deny` / `denied_tools` 时在创建审批单之前拒绝。
    /// `allow` 不会绕过人工审批；`ask` 与默认流程等价（写工具本来就必须人工批准）。
    pub permission_rules: Option<&'a RuleSet>,
    /// 写工具总开关；关闭时 MCP 层直接拒绝写工具并隐藏其定义。
    pub write_tools: bool,
}

/// 返回全部工具定义。顺序就是 `tools/list` 的输出顺序：先只读，后写。
#[must_use]
pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: TOOL_SMARTLINK_STATUS,
            description: "只读：查看 SmartLink teamserver 的健康状态与当前操作员身份（用户名、角色、鉴权方式）。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {},
                "required": [],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_LIST,
            description: "只读：列出当前操作员可见的 agent 会话摘要，可按在线状态过滤并分页。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["active", "inactive", "all"],
                        "description": "按在线状态过滤，默认 all"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 50"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_OFFSET,
                        "description": "跳过条数，默认 0"
                    }
                },
                "required": [],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_SHOW,
            description: "只读：查看单个 agent 的完整详情（主机、用户、进程、监听器、时间戳）。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀；与 agent_list 返回的 AgentID 同一编码"
                    }
                },
                "required": ["agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_OUTPUT,
            description: "只读：读取 agent 已落库的输出条目，可用 since 游标增量拉取。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "since": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "只返回行号大于该值的条目；不传表示从头读取"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 100"
                    }
                },
                "required": ["agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_AUDIT_LIST,
            description: "只读：查询审计日志（记录最新在前），可按动作名过滤并分页。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_LIMIT,
                        "description": "返回条数上限，默认 50"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": MAX_OFFSET,
                        "description": "跳过条数，默认 0"
                    },
                    "action": {
                        "type": "string",
                        "description": "按审计动作名精确过滤，例如 agent.kill"
                    }
                },
                "required": [],
            }),
        },
        ToolDefinition {
            name: TOOL_APPROVAL_STATUS,
            description: "只读：查看一条写操作审批记录的当前状态（待批准/已批准/已拒绝/已过期/已使用/结果未知）。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "approval_id": {
                        "type": "string",
                        "description": "APPROVAL_REQUIRED 响应里返回的审批主键"
                    }
                },
                "required": ["approval_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_RESULT_READ,
            description: "只读：按句柄读取被外置的大结果（工具输出超过 8 KiB 时返回 result_handle）。支持按字节分页，或用 lines 按绝对行号选区读取；每次读取都会校验全文 SHA-256。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "handle": {
                        "type": "string",
                        "pattern": "^rc://result/",
                        "description": "工具输出外置时返回的 result_handle，例如 rc://result/res_<48 位十六进制>"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "起始字节偏移，默认 0；下一页用上一次返回的 next_offset"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE_BYTES,
                        "description": "本次最多返回的字节数，默认 16384"
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["bytes", "lines"],
                        "description": "bytes 按字节切（自动对齐 UTF-8 边界），lines 回退到窗口内最后一个换行之后；默认 bytes"
                    },
                    "lines": {
                        "type": "string",
                        "maxLength": MAX_LINE_SELECTOR_CHARS,
                        "description": "按绝对行号选取，例如 10-20 / 100+20 / 1,5-8 / raw / conflicts；与 offset/limit/mode 二选一"
                    }
                },
                "required": ["handle"],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_EXEC,
            description: "写操作，需要人工审批：在指定 agent 上执行一条命令。首次调用只创建审批并返回 APPROVAL_REQUIRED；操作员批准后用 consent_token 与 approval_id 原样重试。包含删除、关机、清日志等高危片段时按 danger 级别审批。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "command": {
                        "type": "string",
                        "maxLength": MAX_COMMAND_CHARS,
                        "description": "要执行的命令；Windows 走 cmd.exe /c，Linux 走 /bin/sh -c"
                    },
                    "wait": {
                        "type": "boolean",
                        "description": "是否等待任务输出，默认 false（只入队）"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TASK_TIMEOUT_SECS,
                        "description": "wait=true 时的等待秒数，默认 60"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["agent_id", "command"],
            }),
        },
        ToolDefinition {
            name: TOOL_FILE_UPLOAD,
            description: "写操作，需要人工审批：把本机文件上传到 agent 指定路径。单个文件上限 32 MiB。source_path 与 source_glob 二选一；source_glob 必须恰好命中 1 个文件。首次调用只创建审批并返回 APPROVAL_REQUIRED。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "source_path": {
                        "type": "string",
                        "description": "本机工作区内的文件路径；绝对路径，或相对 RC_AI_WORKSPACE 的路径。与 source_glob 二选一"
                    },
                    "source_glob": {
                        "type": "string",
                        "description": "本机工作区内的 glob 模式（相对路径，支持 * ? [...] **）。必须恰好命中 1 个文件；与 source_path 二选一"
                    },
                    "remote_path": {
                        "type": "string",
                        "description": "目标机上的落地路径"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["agent_id", "remote_path"],
            }),
        },
        ToolDefinition {
            name: TOOL_FILE_DOWNLOAD,
            description: "写操作，需要人工审批：从 agent 拉取文件并写入本机下载目录。首次调用只创建审批并返回 APPROVAL_REQUIRED。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "remote_path": {
                        "type": "string",
                        "description": "目标机上的文件路径"
                    },
                    "target_path": {
                        "type": "string",
                        "description": "下载目录内的相对文件名；不传则用远端文件名。禁止绝对路径与 .."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TASK_TIMEOUT_SECS,
                        "description": "等待 loot 落库的秒数，默认 120"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["agent_id", "remote_path"],
            }),
        },
        ToolDefinition {
            name: TOOL_SCREENSHOT,
            description: "写操作，需要人工审批：让 agent 抓取一次屏幕截图，并把图片原样返回（PNG 或 BMP）。首次调用只创建审批并返回 APPROVAL_REQUIRED。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "agent 的十六进制 ID，可带 0x 前缀"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TASK_TIMEOUT_SECS,
                        "description": "等待截图落库的秒数，默认 60"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_AGENT_KILL,
            description: "高危写操作，需要人工审批：注销并终止 agent。批准时必须精确输入 agent ID。首次调用只创建审批并返回 APPROVAL_REQUIRED。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": {
                        "type": ["string", "integer"],
                        "description": "要终止的 agent 十六进制 ID"
                    },
                    "confirm_agent_id": {
                        "type": ["string", "integer"],
                        "description": "必须与 agent_id 完全一致，用于防止误杀"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["agent_id", "confirm_agent_id"],
            }),
        },
        ToolDefinition {
            name: TOOL_LISTENER_CONTROL,
            description: "写操作，需要人工审批：启动或停止一个监听器。停止按 danger 级别审批。首次调用只创建审批并返回 APPROVAL_REQUIRED。",
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "name": {
                        "type": "string",
                        "pattern": "^[A-Za-z0-9._-]+$",
                        "description": "监听器名称"
                    },
                    "action": {
                        "type": "string",
                        "enum": ["start", "stop"],
                        "description": "start 启动，stop 停止"
                    },
                    "consent_token": {
                        "type": "string",
                        "description": "人工批准后的一次性令牌；首次调用不要填"
                    },
                    "approval_id": {
                        "type": "string",
                        "description": "与 consent_token 配套的审批主键；首次调用不要填"
                    }
                },
                "required": ["name", "action"],
            }),
        },
    ]
}
/// 超过内联上限的工具数据落盘，只把句柄信封留给模型。
///
/// 两条例外：
/// - 截图是二进制，走 `image` 字段，不参与 JSON 外置；
/// - `result_read` 的分页正文本身就是给模型看的，再外置会无限套娃。
fn externalize_if_large(
    store: &ResultStore,
    tool: &str,
    mut data: ToolData,
) -> Result<ToolData, ToolError> {
    if data.image.is_some() || tool == TOOL_RESULT_READ {
        return Ok(data);
    }
    let serialized = serde_json::to_vec(&data.data).map_err(|error| {
        ToolError::new(ErrorCode::ServerError, format!("序列化工具结果失败：{error}"))
    })?;
    if serialized.len() <= INLINE_MAX_BYTES {
        return Ok(data);
    }
    let stored = store.put(tool, &serialized).map_err(|error| {
        ToolError::new(error.code, format!("工具结果外置失败：{}", error.message))
    })?;
    tracing::info!(
        tool,
        bytes = serialized.len(),
        result_id = %stored.meta.result_id,
        "工具输出超过内联上限，已改走结果库句柄"
    );
    data.data = stored.envelope();
    data.truncated = data.truncated || stored.meta.truncated;
    Ok(data)
}

/// 调用一个工具。
///
/// 流程固定：策略白名单 → 逐个消费已知参数 → 确认没有剩余参数 →
/// 只读工具直接发请求；写工具先创建人工审批，或校验一次性 token，
/// 通过后才允许发请求。任何一步失败都尽可能不产生副作用。
pub async fn call_tool(
    ctx: &ToolContext<'_>,
    name: &str,
    arguments: Option<&Map<String, Value>>,
) -> Result<ToolSuccess, ToolError> {
    let policy = policy::policy_for(name)
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, format!("未知工具 {name}")))?;
    let started = Instant::now();
    let mut args = Args::new(name, arguments);

    let data = if policy.read_only {
        match name {
            TOOL_SMARTLINK_STATUS => {
                args.finish()?;
                ToolData::plain(smartlink_status(ctx.client).await?)
            }
            TOOL_AGENT_LIST => {
                let status = args.optional_status()?;
                let limit =
                    args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_PAGE_LIMIT);
                let offset = args.optional_u64("offset", 0, MAX_OFFSET)?.unwrap_or(0);
                args.finish()?;
                agent_list(ctx.client, status, limit, offset).await?
            }
            TOOL_AGENT_SHOW => {
                let agent_id = args.required_agent_id()?;
                args.finish()?;
                ToolData::plain(agent_show(ctx.client, &agent_id).await?)
            }
            TOOL_AGENT_OUTPUT => {
                let agent_id = args.required_agent_id()?;
                let since = args.optional_u64("since", 0, MAX_SINCE)?.map(|value| value as i64);
                let limit =
                    args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_OUTPUT_LIMIT);
                args.finish()?;
                agent_output(ctx.client, &agent_id, since, limit).await?
            }
            TOOL_AUDIT_LIST => {
                let limit =
                    args.optional_u64("limit", 1, MAX_PAGE_LIMIT)?.unwrap_or(DEFAULT_PAGE_LIMIT);
                let offset = args.optional_u64("offset", 0, MAX_OFFSET)?.unwrap_or(0);
                let action = args.optional_str("action")?;
                args.finish()?;
                audit_list(ctx.client, limit, offset, action).await?
            }
            TOOL_APPROVAL_STATUS => {
                let approval_id = args.required_str("approval_id")?;
                args.finish()?;
                ToolData::plain(approval_status(ctx, &approval_id)?)
            }
            TOOL_RESULT_READ => {
                let handle = args.required_str("handle")?;
                let lines = args.optional_str("lines")?;
                if let Some(selector) = lines {
                    // 行号与字节偏移是两套坐标，同时给会让“从哪开始读”产生歧义；
                    // 不做优先级猜测，直接让调用方二选一。
                    for field in ["offset", "limit", "mode"] {
                        if args.take(field).is_some() {
                            return Err(ToolError::invalid_args(format!(
                                "工具 {TOOL_RESULT_READ}：lines 不能与 {field} 同时使用"
                            )));
                        }
                    }
                    args.finish()?;
                    ToolData::plain(
                        ctx.results.read_lines(&handle, &selector, ctx.operator)?.to_json(),
                    )
                } else {
                    let offset = args.optional_u64("offset", 0, u64::MAX)?.unwrap_or(0);
                    let limit =
                        args.optional_u64("limit", 1, MAX_PAGE_BYTES)?.unwrap_or(MAX_PAGE_BYTES);
                    let mode = args
                        .optional_str("mode")?
                        .map(|raw| ReadMode::parse(&raw))
                        .transpose()?
                        .unwrap_or(ReadMode::Bytes);
                    args.finish()?;
                    ToolData::plain(
                        ctx.results.read(&handle, offset, limit, mode, ctx.operator)?.to_json(),
                    )
                }
            }
            // 策略表里 read_only 与名字一一对应，走到这里说明两张表漂移了。
            other => {
                return Err(ToolError::new(
                    ErrorCode::PolicyDenied,
                    format!("工具 {other} 标为只读但缺少实现"),
                ));
            }
        }
    } else {
        match name {
            TOOL_AGENT_EXEC => agent_exec(ctx, &mut args).await?,
            TOOL_FILE_UPLOAD => file_upload(ctx, &mut args).await?,
            TOOL_FILE_DOWNLOAD => file_download(ctx, &mut args).await?,
            TOOL_SCREENSHOT => screenshot(ctx, &mut args).await?,
            TOOL_AGENT_KILL => agent_kill(ctx, &mut args).await?,
            TOOL_LISTENER_CONTROL => listener_control(ctx, &mut args).await?,
            other => {
                return Err(ToolError::new(
                    ErrorCode::Unsupported,
                    format!("工具 {other} 尚未实现"),
                ));
            }
        }
    };

    let data = externalize_if_large(ctx.results, name, data)?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(ToolSuccess {
        data: data.data,
        meta: ToolMeta { duration_ms, truncated: data.truncated, next_cursor: data.next_cursor },
        image: data.image,
    })
}

/// 生成成功信封。图片字节不进入 JSON，由 MCP 层单独的 `image` content 承载。
#[must_use]
pub fn success_envelope(tool: &str, success: &ToolSuccess) -> Value {
    json!({
        "ok": true,
        "tool": tool,
        "data": success.data,
        "meta": {
            "duration_ms": success.meta.duration_ms,
            "truncated": success.meta.truncated,
            "next_cursor": success.meta.next_cursor,
        },
        "image": success.image.as_ref().map(|image| json!({
            "mime_type": image.mime_type,
            "size_bytes": image.data.len(),
        })),
    })
}

/// 生成失败信封。
#[must_use]
pub fn error_envelope(tool: &str, error: &ToolError) -> Value {
    json!({
        "ok": false,
        "tool": tool,
        "error": error.to_json(),
    })
}

/// 校验 agent id，并返回应原样传给 teamserver 的文本。
///
/// 语义必须与 `teamserver/src/api/mod.rs::parse_api_agent_id` 完全一致：
/// 去空白 → 去掉可选 `0x` / `0X` 前缀 → 按**十六进制**解析成 `u32`。
/// 因此纯数字 `"256"` 表示 `0x256`，不是十进制 256。这里复刻同一套规则，
/// 只是为了在本地就返回 `INVALID_ARGS`，而不是让服务端回 400。
pub fn validate_agent_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::invalid_args("agent_id 不能为空"));
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    if u32::from_str_radix(digits, 16).is_err() {
        return Err(ToolError::invalid_args(format!(
            "agent_id {trimmed:?} 不是合法的 32 位十六进制 ID（可带 0x 前缀）"
        )));
    }
    Ok(trimmed.to_owned())
}

/// `smartlink_status`：健康检查 + 当前操作员。
async fn smartlink_status(client: &TeamserverClient) -> Result<Value, ToolError> {
    let health = client.get_json("/api/v1/health", &[]).await?;
    let operator = client.get_json("/api/v1/operators/whoami", &[]).await?;
    Ok(json!({ "health": health, "operator": operator }))
}

/// `agent_list`：服务端不支持过滤与分页，全部在客户端完成。
async fn agent_list(
    client: &TeamserverClient,
    status: Option<bool>,
    limit: u64,
    offset: u64,
) -> Result<ToolData, ToolError> {
    let response = client.get_json("/api/v1/agents", &[]).await?;
    let agents = response
        .as_array()
        .ok_or_else(|| ToolError::server_error("GET /agents 的返回值不是数组"))?;

    // status 为 None 表示不过滤；否则按 Active 字段比较。
    let filtered: Vec<&Value> = agents
        .iter()
        .filter(|agent| match status {
            None => true,
            Some(expected) => {
                agent.get("Active").and_then(Value::as_bool).unwrap_or(false) == expected
            }
        })
        .collect();

    let total = filtered.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let page_len = usize::try_from(limit).unwrap_or(usize::MAX);
    let end = start.saturating_add(page_len).min(total);
    let items: Vec<Value> = filtered[start..end].iter().map(|agent| (*agent).clone()).collect();
    let returned = items.len();
    let has_more = end < total;

    Ok(ToolData {
        data: json!({
            "items": items,
            "total": total,
            "offset": start,
            "returned": returned,
        }),
        truncated: has_more,
        next_cursor: if has_more { Some(end.to_string()) } else { None },
        image: None,
    })
}

/// `agent_show`：直接透传服务端的脱敏结构。
async fn agent_show(client: &TeamserverClient, agent_id: &str) -> Result<Value, ToolError> {
    let path = format!("/api/v1/agents/{agent_id}");
    client.get_json(&path, &[]).await
}

/// `agent_output`：服务端只接受 `since`，`limit` 在客户端截断。
async fn agent_output(
    client: &TeamserverClient,
    agent_id: &str,
    since: Option<i64>,
    limit: u64,
) -> Result<ToolData, ToolError> {
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(value) = since {
        query.push(("since", value.to_string()));
    }
    let path = format!("/api/v1/agents/{agent_id}/output");
    let page = client.get_json(&path, &query).await?;

    let entries = page
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::server_error("GET /agents/{id}/output 缺少 entries 数组"))?;
    let total = entries.len();
    let end = usize::try_from(limit).unwrap_or(usize::MAX).min(total);
    // 服务端按行号升序返回，取最早的 N 条，配合 next_since 可以连续往前推。
    let returned: Vec<Value> = entries[..end].to_vec();
    let next_since = returned.last().and_then(|entry| entry.get("id")).and_then(Value::as_i64);

    Ok(ToolData {
        data: json!({
            "entries": returned,
            "total": total,
            "next_since": next_since,
        }),
        truncated: end < total,
        next_cursor: next_since.map(|value| value.to_string()),
        image: None,
    })
}

/// `audit_list`：分页交给服务端，`next_cursor` 用下一页的 offset。
async fn audit_list(
    client: &TeamserverClient,
    limit: u64,
    offset: u64,
    action: Option<String>,
) -> Result<ToolData, ToolError> {
    let mut query: Vec<(&str, String)> =
        vec![("limit", limit.to_string()), ("offset", offset.to_string())];
    if let Some(value) = action {
        query.push(("action", value));
    }
    let page = client.get_json("/api/v1/audit", &query).await?;

    let returned =
        page.get("items").and_then(Value::as_array).map(|items| items.len()).unwrap_or(0) as u64;
    let total = page.get("total").and_then(Value::as_u64).unwrap_or(0);
    let next = offset.saturating_add(returned);
    let has_more = next < total;

    Ok(ToolData {
        data: page,
        truncated: has_more,
        next_cursor: if has_more { Some(next.to_string()) } else { None },
        image: None,
    })
}

/// `approval_status`：只读本地审批库，不发任何网络请求。
fn approval_status(ctx: &ToolContext<'_>, approval_id: &str) -> Result<Value, ToolError> {
    let record = ctx.approvals.get(approval_id.trim())?;
    Ok(record.public_json())
}
/// 写工具解析出的一次性凭据。
#[derive(Debug)]
struct Consent {
    /// 审批主键。
    approval_id: String,
    /// 人工批准时签发的一次性 token。
    token: String,
}

/// 写工具创建审批所需的材料。
struct WritePlan {
    /// 工具名。
    tool: &'static str,
    /// 风险级别；`agent_exec` 与 `listener stop` 会动态升级。
    risk: RiskLevel,
    /// 规范化前的原始参数，用于算哈希与落盘核对。
    args: Map<String, Value>,
    /// 面向人的一行摘要，不含命令正文。
    summary: String,
    /// 关联 agent。
    agent_id: Option<String>,
    /// 高危操作必须精确确认的目标。
    target: Option<String>,
}

/// 写工具的统一流程：创建审批 → 校验 token → 执行 → 结算状态。
///
/// 结算规则刻意保守：
/// - 执行成功：`mark_used`，token 作废；
/// - 确定没发出去（4xx）：`release`，token 仍可重试；
/// - 可能已发出去（超时 / 断连 / 5xx）：`mark_unknown`，禁止自动重放。
async fn run_write_tool<Fut>(
    ctx: &ToolContext<'_>,
    plan: WritePlan,
    consent: Option<Consent>,
    op: impl FnOnce() -> Fut,
) -> Result<ToolData, ToolError>
where
    Fut: std::future::Future<Output = WriteOutcome>,
{
    // 拒绝规则先于审批：命中即返回策略拒绝，不创建审批单，也不消耗 consent token。
    // 只执行拒绝语义；`allow` 不绕过人工审批（见 `ToolContext::permission_rules`）。
    if let Some(rules) = ctx.permission_rules {
        // 匹配对象用规范化前的原始参数，与规则表的 `subject_of` 约定一致。
        let input = serde_json::to_string(&plan.args).unwrap_or_default();
        if let Verdict::Deny { reason } = rules.evaluate(plan.tool, &input, None) {
            tracing::warn!(tool = plan.tool, reason = %reason, "工具调用被权限规则拒绝");
            return Err(ToolError::new(ErrorCode::PolicyDenied, format!("权限规则拒绝：{reason}")));
        }
    }

    let canonical = canonical_args(&plan.args);
    let hash = args_sha256(&canonical);

    let Some(consent) = consent else {
        let record = ctx.approvals.create(NewApproval {
            tool: plan.tool,
            risk: plan.risk,
            args: canonical,
            summary: plan.summary,
            agent_id: plan.agent_id.clone(),
            target: plan.target.clone(),
            operator: ctx.operator,
            session_id: ctx.session_id,
            ttl_secs: None,
            client: Some(CLIENT_MCP),
        })?;
        let confirm_hint =
            plan.target.as_deref().map(|target| format!(" --confirm {target}")).unwrap_or_default();
        let expires_at = format_rfc3339(record.expires_unix);
        return Err(ToolError::new(
            ErrorCode::ApprovalRequired,
            format!(
                "工具 {} 是写操作，必须由人工批准。审批摘要：{}。请在运行 MCP 的机器上执行 \
                 `red-cell-cli ai approvals approve {}{confirm_hint}`，\
                 然后把返回的 consent_token 和 approval_id 一起放进本次工具参数原样重试；\
                 审批 {} 将在 {expires_at} 过期。",
                plan.tool, record.summary, record.approval_id, record.approval_id,
            ),
        )
        .with_approval(&record.approval_id, expires_at, &record.args_sha256));
    };

    ctx.approvals.authorize_token(
        &consent.approval_id,
        &consent.token,
        &TokenBinding {
            tool: plan.tool,
            args_sha256: &hash,
            target: plan.target.as_deref(),
            operator: ctx.operator,
            session_id: ctx.session_id,
            agent_id: plan.agent_id.as_deref(),
        },
    )?;

    let outcome = op().await;
    match outcome.result {
        Ok(data) => {
            if let Err(error) = ctx.approvals.mark_used(&consent.approval_id) {
                tracing::warn!(
                    approval_id = %consent.approval_id,
                    %error,
                    "审批执行成功，但标记已使用失败"
                );
            }
            Ok(data)
        }
        Err(error) => {
            if outcome.dispatched {
                if let Err(mark) = ctx.approvals.mark_unknown(&consent.approval_id) {
                    tracing::warn!(
                        approval_id = %consent.approval_id,
                        %mark,
                        "标记审批结果未知失败"
                    );
                }
            } else if let Err(mark) = ctx.approvals.release(&consent.approval_id) {
                tracing::warn!(
                    approval_id = %consent.approval_id,
                    %mark,
                    "释放审批失败"
                );
            }
            Err(error)
        }
    }
}

/// 命令是否命中高危片段（只做小写子串匹配）。
fn is_dangerous_command(command: &str) -> bool {
    let lowered = command.to_lowercase();
    DANGEROUS_COMMAND_PATTERNS.iter().any(|pattern| lowered.contains(pattern))
}

/// 把命令语义评估压成一行审批摘要。
///
/// 摘要刻意不含命令正文：审批记录会落盘，命令里可能带口令或敏感路径。
fn command_risk_summary(assessment: &CommandAssessment) -> String {
    let severity = assessment.highest_severity().map_or(SUMMARY_NONE, RiskSeverity::as_str);
    if assessment.findings.is_empty() {
        return format!("意图={}；最高风险={severity}", assessment.intent);
    }
    let kinds = assessment
        .findings
        .iter()
        .map(|finding| finding.kind.as_str())
        .collect::<Vec<_>>()
        .join(",");
    format!("意图={}；最高风险={severity}；信号={kinds}", assessment.intent)
}

/// `agent_exec`：投递命令任务，可选等待输出。
async fn agent_exec(ctx: &ToolContext<'_>, args: &mut Args<'_>) -> Result<ToolData, ToolError> {
    let agent_id = args.required_agent_id()?;
    let command = args.required_command()?;
    let wait = args.optional_bool("wait")?.unwrap_or(false);
    let timeout_secs = args
        .optional_u64("timeout_secs", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TASK_TIMEOUT_SECS);
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    // 语义评估只用于“审批信息 + 档位”，真正的边界仍是人工审批。
    let assessment = command_risk::assess(&command);
    // 两套判定取并集：旧关键词表覆盖 Windows 专有工具（如 wevtutil），
    // 语义分类覆盖通用的破坏性、提权与写重定向命令。
    let keyword_danger = is_dangerous_command(&command);
    let semantic_danger = assessment.requires_exact_target();
    let danger = keyword_danger || semantic_danger;
    if danger {
        tracing::warn!(
            agent = %agent_id,
            intent = assessment.intent.as_str(),
            severity = assessment.highest_severity().map_or(SUMMARY_NONE, RiskSeverity::as_str),
            first_command = %assessment.first_command,
            keyword_hit = keyword_danger,
            "agent_exec 命令被判为高危，批准时必须精确输入 agent ID"
        );
    }
    let plan = WritePlan {
        tool: TOOL_AGENT_EXEC,
        risk: if danger { RiskLevel::Danger } else { RiskLevel::Confirm },
        args: raw,
        summary: format!(
            "在 agent {agent_id} 上执行命令（{} 个字符；{}；危险片段={}）",
            command.chars().count(),
            command_risk_summary(&assessment),
            if keyword_danger { "命中" } else { "未命中" }
        ),
        agent_id: Some(agent_id.clone()),
        target: danger.then(|| agent_id.clone()),
    };

    let target_agent = agent_id.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let body = json!({
            "CommandLine": command,
            "CommandID": COMMAND_PROC_CREATE_ID,
            "DemonID": target_agent,
            "TaskID": "",
            "SubCommand": "create",
            "Arguments": format_proc_create_args(&command),
        });
        let path = format!("/api/v1/agents/{target_agent}/task");
        let queued = match ctx.client.post_json(&path, &body).await {
            Ok(value) => value,
            Err(error) => return first_call_failed(error),
        };
        let Some(task_id) = queued.get("task_id").and_then(Value::as_str).map(str::to_owned) else {
            return WriteOutcome {
                result: Err(ToolError::server_error("POST /agents/{id}/task 响应缺少 task_id")),
                dispatched: true,
            };
        };
        if !wait {
            return WriteOutcome {
                result: Ok(ToolData::plain(json!({
                    "task_id": task_id,
                    "queued": queued,
                    "waited": false,
                }))),
                dispatched: true,
            };
        }
        match wait_for_output(ctx.client, &target_agent, &task_id, timeout_secs).await {
            Ok(wait) => {
                let output = wait
                    .entries
                    .iter()
                    .filter_map(|entry| entry.get("output").and_then(Value::as_str))
                    .collect::<Vec<&str>>()
                    .join("\n");
                let exit_code = wait
                    .entries
                    .iter()
                    .rev()
                    .find_map(|entry| entry.get("exit_code").and_then(Value::as_i64));
                // 提示里要带真实 task_id，先留一份再交给 JSON。
                let task_id_for_note = task_id.clone();
                let mut payload = json!({
                    "task_id": task_id,
                    "queued": queued,
                    "waited": true,
                    "timed_out": wait.timed_out,
                    "output": output,
                    "exit_code": exit_code,
                    "entries": wait.entries,
                });
                // 超时不是失败：命令可能仍在目标机上执行，模型据此继续轮询而不是重发。
                if wait.timed_out {
                    payload["note"] = json!(format!(
                        "等待 {timeout_secs} 秒仍无输出，任务已入队且可能仍在执行；用 agent_output 按 task_id={task_id_for_note} 继续查询，不要重复投递"
                    ));
                }
                WriteOutcome { result: Ok(ToolData::plain(payload)), dispatched: true }
            }
            Err(error) => WriteOutcome { result: Err(error), dispatched: true },
        }
    })
    .await
}

/// 一次输出轮询的结果：命中的条目与是否因超时结束。
struct OutputWait {
    /// 属于该任务的输出条目；超时时可能为空。
    entries: Vec<Value>,
    /// `true` 表示达到等待上限，任务可能仍在执行。
    timed_out: bool,
}

/// 轮询输出，直到出现属于该任务的条目；超时返回 `timed_out = true` 而不是错误。
async fn wait_for_output(
    client: &TeamserverClient,
    agent_id: &str,
    task_id: &str,
    timeout_secs: u64,
) -> Result<OutputWait, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let path = format!("/api/v1/agents/{agent_id}/output");
    let mut cursor: Option<i64> = None;
    let mut collected: Vec<Value> = Vec::new();

    loop {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(since) = cursor {
            query.push(("since", since.to_string()));
        }
        let page = client.get_json(&path, &query).await?;
        let entries =
            page.get("entries").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        for entry in entries {
            if let Some(id) = entry.get("id").and_then(Value::as_i64) {
                cursor = Some(cursor.map_or(id, |current| current.max(id)));
            }
            if output_matches_task(entry, task_id) {
                collected.push(entry.clone());
            }
        }
        if !collected.is_empty() {
            return Ok(OutputWait { entries: collected, timed_out: false });
        }
        if Instant::now() >= deadline {
            return Ok(OutputWait { entries: collected, timed_out: true });
        }
        sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 判断一条输出是否属于指定任务：先比 `task_id`，再按十六进制比 `request_id`。
fn output_matches_task(entry: &Value, task_id: &str) -> bool {
    if entry.get("task_id").and_then(Value::as_str) == Some(task_id) {
        return true;
    }
    let digits = task_id.trim().trim_start_matches("0x").trim_start_matches("0X");
    let Ok(expected) = u32::from_str_radix(digits, 16) else {
        return false;
    };
    entry.get("request_id").and_then(Value::as_u64) == Some(u64::from(expected))
}
/// 上传源参数的两种写法：明确路径，或工作区内 glob。
#[derive(Debug, Clone, PartialEq, Eq)]
enum UploadSource {
    /// 明确路径（绝对路径或相对工作区），沿用原有校验。
    Path(String),
    /// 工作区相对 glob 模式，必须恰好展开成 1 个文件。
    Glob(String),
}

/// 校验 `source_path` / `source_glob` 的二选一关系。
///
/// 同时提供时直接拒绝：两个值可能指向不同文件，替模型选一个等于猜。
/// 空白串按“没给”处理，避免空路径被拼成工作区根目录后误判。
fn select_upload_source(
    source_path: Option<String>,
    source_glob: Option<String>,
) -> Result<UploadSource, ToolError> {
    match (source_path, source_glob) {
        (Some(_), Some(_)) => {
            Err(ToolError::invalid_args("参数 source_path 与 source_glob 只能二选一，不能同时提供"))
        }
        (Some(path), None) => {
            if path.trim().is_empty() {
                return Err(ToolError::invalid_args("参数 source_path 不能为空"));
            }
            Ok(UploadSource::Path(path))
        }
        (None, Some(pattern)) => {
            if pattern.trim().is_empty() {
                return Err(ToolError::invalid_args("参数 source_glob 不能为空"));
            }
            Ok(UploadSource::Glob(pattern))
        }
        (None, None) => {
            Err(ToolError::invalid_args("缺少上传源：请提供 source_path 或 source_glob 之一"))
        }
    }
}

/// 把 glob 校验/收集失败映射成稳定错误码。
///
/// 模式写错属于调用方参数问题（`INVALID_ARGS`）；工作区根目录不可用属于
/// 策略拒绝（`POLICY_DENIED`）。两者都不会创建审批。
fn glob_violation_to_tool_error(error: GlobError) -> ToolError {
    let message = format!("上传源 glob 校验失败：{error}");
    match error {
        GlobError::WorkspaceUnavailable { .. } => ToolError::new(ErrorCode::PolicyDenied, message),
        GlobError::EmptyPattern
        | GlobError::PatternTooLong { .. }
        | GlobError::InvalidPattern { .. } => ToolError::invalid_args(message),
    }
}

/// 在工作区内展开 `source_glob`，要求恰好命中 1 个文件，返回相对路径。
///
/// 多命中时不替模型挑目标：上传会覆盖目标机文件，猜错的代价比失败高。
/// 命中数达到上限（截断）同样拒绝，因为没遍历到的文件可能也匹配。
fn resolve_upload_glob(ctx: &ToolContext<'_>, pattern: &str) -> Result<String, ToolError> {
    let Some(root) = ctx.workspace_root else {
        return Err(ToolError::new(
            ErrorCode::PolicyDenied,
            "工作区根目录不可用，拒绝读取本地文件；请检查 RC_AI_WORKSPACE",
        ));
    };
    let (mut matches, truncated) =
        glob::collect_files(root, pattern, glob::DEFAULT_MAX_DEPTH, glob::DEFAULT_MAX_PATHS)
            .map_err(glob_violation_to_tool_error)?;

    if truncated {
        return Err(ToolError::invalid_args(format!(
            "上传源 glob {pattern:?} 命中达到上限 {} 个（已截断），无法确定唯一目标；请收窄模式",
            glob::DEFAULT_MAX_PATHS
        )));
    }
    if matches.is_empty() {
        return Err(ToolError::invalid_args(format!(
            "上传源 glob {pattern:?} 没有命中任何文件；请检查模式或改用 source_path"
        )));
    }
    if matches.len() > 1 {
        let hints: Vec<&str> =
            matches.iter().take(GLOB_CANDIDATE_HINTS).map(String::as_str).collect();
        return Err(ToolError::invalid_args(format!(
            "上传源 glob {pattern:?} 命中 {} 个文件，无法确定唯一目标；请收窄模式。候选：{}",
            matches.len(),
            hints.join(", ")
        )));
    }
    // 恰好 1 个：上面的判空已经排除空表，这里不会落空。
    matches
        .pop()
        .ok_or_else(|| ToolError::invalid_args(format!("上传源 glob {pattern:?} 没有命中任何文件")))
}

/// 解析上传源路径，并把它钉死在配置的工作区内。
///
/// 绝对路径先 canonicalize（源文件必须存在）再比较真实前缀；相对路径交给
/// [`workspace::assert_within_workspace`]，同时拒绝 `..`、反斜杠和符号链接逃逸。
/// 任何失败都发生在创建审批之前，模型无法借审批单探测工作区外的文件。
fn resolve_upload_source(ctx: &ToolContext<'_>, source_path: &str) -> Result<PathBuf, ToolError> {
    let Some(root) = ctx.workspace_root else {
        return Err(ToolError::new(
            ErrorCode::PolicyDenied,
            "工作区根目录不可用，拒绝读取本地文件；请检查 RC_AI_WORKSPACE",
        ));
    };

    let raw = Path::new(source_path);
    if raw.is_absolute() {
        let canonical_root = root.canonicalize().map_err(|_| {
            ToolError::new(
                ErrorCode::PolicyDenied,
                "工作区根目录不可用，拒绝读取本地文件；请检查 RC_AI_WORKSPACE",
            )
        })?;
        let canonical_source = raw.canonicalize().map_err(|error| {
            ToolError::invalid_args(format!("读取本地文件 {source_path} 失败：{error}"))
        })?;
        if !canonical_source.starts_with(&canonical_root) {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!("上传源文件不在工作区内：{source_path}"),
            ));
        }
        Ok(canonical_source)
    } else {
        workspace::assert_within_workspace(root, source_path)
            .map_err(workspace_violation_to_tool_error)
    }
}

/// 把工作区校验失败映射成稳定错误码。
///
/// 语法错误属于调用方参数问题，返回 `INVALID_ARGS`；真实越界或根目录不可用
/// 属于策略拒绝，返回 `POLICY_DENIED`，两者都不能创建审批。
fn workspace_violation_to_tool_error(violation: PathViolation) -> ToolError {
    let message = format!("上传源路径校验失败：{violation}");
    match violation {
        PathViolation::EscapesWorkspace { .. } | PathViolation::WorkspaceUnavailable => {
            ToolError::new(ErrorCode::PolicyDenied, message)
        }
        _ => ToolError::invalid_args(message),
    }
}

/// `file_upload`：读本机文件 → base64 → 投递上传任务。
///
/// 源文件用 `source_path`（绝对或相对工作区）或 `source_glob`（工作区相对模式，
/// 必须恰好命中 1 个文件）指定，两者只能二选一。
async fn file_upload(ctx: &ToolContext<'_>, args: &mut Args<'_>) -> Result<ToolData, ToolError> {
    let agent_id = args.required_agent_id()?;
    let path_arg = args.optional_str("source_path")?;
    let glob_arg = args.optional_str("source_glob")?;
    let remote_path = args.required_str("remote_path")?;
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    // source_path 与 source_glob 二选一；glob 在这里就展开成唯一文件，
    // 任何失败都发生在创建审批之前。
    let mut glob_note: Option<String> = None;
    let source = match select_upload_source(path_arg, glob_arg)? {
        UploadSource::Path(path) => path,
        UploadSource::Glob(pattern) => {
            let resolved = resolve_upload_glob(ctx, &pattern)?;
            glob_note = Some(pattern);
            resolved
        }
    };

    // 先在本地确认路径落在工作区内、文件可读、大小合法，
    // 避免创建一条注定失败或越权的审批。glob 结果也再走一遍真实层校验，
    // 让“遍历得到”与“模型直给”的路径共享同一道防线。
    let local = resolve_upload_source(ctx, &source)?;
    let local_text = local.to_string_lossy().into_owned();
    let metadata = tokio::fs::metadata(&local).await.map_err(|error| {
        ToolError::invalid_args(format!("读取本地文件 {local_text} 失败：{error}"))
    })?;
    if !metadata.is_file() {
        return Err(ToolError::invalid_args(format!("本地路径 {local_text} 不是普通文件")));
    }
    let size = metadata.len();
    if size > MAX_UPLOAD_BYTES {
        return Err(ToolError::invalid_args(format!(
            "文件 {local_text} 有 {size} 字节，超过上传上限 {MAX_UPLOAD_BYTES} 字节"
        )));
    }

    // 审批摘要写明“文件是怎么选中的”：路径直给还是 glob 唯一命中，
    // 操作员据此判断这是不是模型真正想传的那个文件。
    let glob_note =
        glob_note.map_or_else(String::new, |pattern| format!("，按 glob {pattern:?} 选定"));
    let plan = WritePlan {
        tool: TOOL_FILE_UPLOAD,
        risk: RiskLevel::Confirm,
        args: raw,
        summary: format!(
            "上传本机文件 {local_text} 到 agent {agent_id} 的 {remote_path}（{size} 字节{glob_note}）"
        ),
        agent_id: Some(agent_id.clone()),
        target: None,
    };

    let read_path = local;
    let response_source = local_text;
    let remote = remote_path.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let bytes = match tokio::fs::read(&read_path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return WriteOutcome {
                    result: Err(ToolError::invalid_args(format!(
                        "读取本地文件 {} 失败：{error}",
                        read_path.display()
                    ))),
                    dispatched: false,
                };
            }
        };
        if bytes.len() as u64 > MAX_UPLOAD_BYTES {
            return WriteOutcome {
                result: Err(ToolError::invalid_args(format!(
                    "文件在批准后变大，超过上传上限 {MAX_UPLOAD_BYTES} 字节"
                ))),
                dispatched: false,
            };
        }
        let body = json!({ "remote_path": remote, "content": BASE64.encode(&bytes) });
        let path = format!("/api/v1/agents/{agent_id}/upload");
        match ctx.client.post_json(&path, &body).await {
            Ok(queued) => WriteOutcome {
                result: Ok(ToolData::plain(json!({
                    "task_id": queued.get("task_id").cloned().unwrap_or(Value::Null),
                    "queued": queued,
                    "source_path": response_source,
                    "remote_path": remote,
                    "size_bytes": bytes.len(),
                }))),
                dispatched: true,
            },
            Err(error) => first_call_failed(error),
        }
    })
    .await
}

/// `file_download`：投递下载任务 → 等 loot 落库 → 拉字节写本机。
async fn file_download(ctx: &ToolContext<'_>, args: &mut Args<'_>) -> Result<ToolData, ToolError> {
    let agent_id = args.required_agent_id()?;
    let remote_path = args.required_str("remote_path")?;
    let target_path = args.optional_str("target_path")?;
    let timeout_secs = args
        .optional_u64("timeout_secs", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TRANSFER_TIMEOUT_SECS);
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    let file_name = match target_path {
        Some(name) => validate_download_name(&name)?,
        None => validate_download_name(&default_download_name(&remote_path))?,
    };
    let dir = ctx.download_dir.to_path_buf();

    let plan = WritePlan {
        tool: TOOL_FILE_DOWNLOAD,
        risk: RiskLevel::Confirm,
        args: raw,
        summary: format!("从 agent {agent_id} 下载 {remote_path} 到本机下载目录的 {file_name}"),
        agent_id: Some(agent_id.clone()),
        target: None,
    };

    let remote = remote_path.clone();
    let target_agent = agent_id.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let body = json!({ "remote_path": remote });
        let path = format!("/api/v1/agents/{target_agent}/download");
        let queued = match ctx.client.post_json(&path, &body).await {
            Ok(value) => value,
            Err(error) => return first_call_failed(error),
        };
        let Some(task_id) = queued.get("task_id").and_then(Value::as_str).map(str::to_owned) else {
            return WriteOutcome {
                result: Err(ToolError::server_error("POST /agents/{id}/download 响应缺少 task_id")),
                dispatched: true,
            };
        };
        let loot =
            match wait_for_loot(ctx.client, &target_agent, "download", timeout_secs, |item| {
                item.get("task_id").and_then(Value::as_str) == Some(task_id.as_str())
            })
            .await
            {
                Ok(item) => item,
                Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
            };
        let Some(loot_id) = loot.get("id").and_then(Value::as_i64) else {
            return WriteOutcome {
                result: Err(ToolError::server_error("loot 列表项缺少 id")),
                dispatched: true,
            };
        };
        let path = format!("/api/v1/loot/{loot_id}");
        let bytes = match ctx.client.get_bytes(&path).await {
            Ok((bytes, _content_type)) => bytes,
            Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
        };
        if let Err(error) = tokio::fs::create_dir_all(&dir).await {
            return WriteOutcome {
                result: Err(ToolError::server_error(format!(
                    "创建下载目录 {} 失败：{error}",
                    dir.display()
                ))),
                dispatched: true,
            };
        }
        let final_path = dir.join(&file_name);
        let part_path = dir.join(format!("{file_name}.part"));
        if let Err(error) = tokio::fs::write(&part_path, &bytes).await {
            return WriteOutcome {
                result: Err(ToolError::server_error(format!(
                    "写入临时文件 {} 失败：{error}",
                    part_path.display()
                ))),
                dispatched: true,
            };
        }
        if let Err(error) = tokio::fs::rename(&part_path, &final_path).await {
            return WriteOutcome {
                result: Err(ToolError::server_error(format!(
                    "重命名到 {} 失败：{error}",
                    final_path.display()
                ))),
                dispatched: true,
            };
        }
        WriteOutcome {
            result: Ok(ToolData::plain(json!({
                "task_id": task_id,
                "loot_id": loot_id,
                "path": final_path.display().to_string(),
                "size_bytes": bytes.len(),
                "loot": loot,
            }))),
            dispatched: true,
        }
    })
    .await
}

/// 轮询 loot 列表，直到匹配到目标条目或超时。
async fn wait_for_loot<M>(
    client: &TeamserverClient,
    agent_id: &str,
    kind: &str,
    timeout_secs: u64,
    matches: M,
) -> Result<Value, ToolError>
where
    M: Fn(&Value) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let query: Vec<(&str, String)> = vec![
        ("kind", kind.to_owned()),
        ("agent_id", agent_id.to_owned()),
        ("limit", "50".to_owned()),
    ];
    loop {
        let page = client.get_json("/api/v1/loot", &query).await?;
        if let Some(items) = page.get("items").and_then(Value::as_array) {
            if let Some(found) = items.iter().find(|item| matches(item)) {
                return Ok(found.clone());
            }
        }
        if Instant::now() >= deadline {
            return Err(ToolError::new(
                ErrorCode::Timeout,
                format!("等待 {kind} 结果超时（{timeout_secs} 秒）；目标可能没有回传或仍在传输"),
            ));
        }
        sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 校验下载落盘名：只能是单段相对文件名，禁止绝对路径、`..` 与子目录。
fn validate_download_name(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::invalid_args("下载文件名不能为空"));
    }
    let mut components = Path::new(trimmed).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => Ok(name.to_string_lossy().into_owned()),
        _ => Err(ToolError::invalid_args(format!(
            "下载文件名只能是单个相对文件名（禁止绝对路径、.. 与子目录），收到 {trimmed:?}"
        ))),
    }
}

/// 从远端路径取文件名，兼容 Windows 与 POSIX 分隔符。
fn default_download_name(remote_path: &str) -> String {
    let normalized = remote_path.replace('\\', "/");
    // 跳过结尾的空段，`dir/` 与 `dir` 应当得到同一个名字。
    normalized
        .rsplit('/')
        .map(str::trim)
        .find(|segment| !segment.is_empty())
        .unwrap_or_default()
        .to_owned()
}
/// `screenshot`：投递 2510 任务 → 取 request_id → 等截图 loot → 返回图片字节。
async fn screenshot(ctx: &ToolContext<'_>, args: &mut Args<'_>) -> Result<ToolData, ToolError> {
    let agent_id = args.required_agent_id()?;
    let timeout_secs = args
        .optional_u64("timeout_secs", 1, MAX_TASK_TIMEOUT_SECS)?
        .unwrap_or(DEFAULT_TASK_TIMEOUT_SECS);
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    let plan = WritePlan {
        tool: TOOL_SCREENSHOT,
        risk: RiskLevel::Confirm,
        args: raw,
        summary: format!("让 agent {agent_id} 抓取一次屏幕截图"),
        agent_id: Some(agent_id.clone()),
        target: None,
    };

    let target_agent = agent_id.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let body = json!({
            "CommandLine": "screenshot",
            "CommandID": COMMAND_SCREENSHOT_ID,
            "DemonID": target_agent,
            "TaskID": "",
        });
        let path = format!("/api/v1/agents/{target_agent}/task");
        let queued = match ctx.client.post_json(&path, &body).await {
            Ok(value) => value,
            Err(error) => return first_call_failed(error),
        };
        let Some(task_id) = queued.get("task_id").and_then(Value::as_str).map(str::to_owned) else {
            return WriteOutcome {
                result: Err(ToolError::server_error("POST /agents/{id}/task 响应缺少 task_id")),
                dispatched: true,
            };
        };
        let request_id =
            match wait_for_request_id(ctx.client, &target_agent, &task_id, timeout_secs).await {
                Ok(value) => value,
                Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
            };
        let loot =
            match wait_for_loot(ctx.client, &target_agent, "screenshot", timeout_secs, |item| {
                item.get("metadata").is_some_and(|meta| request_id_matches(meta, request_id))
            })
            .await
            {
                Ok(item) => item,
                Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
            };
        let Some(loot_id) = loot.get("id").and_then(Value::as_i64) else {
            return WriteOutcome {
                result: Err(ToolError::server_error("截图 loot 缺少 id")),
                dispatched: true,
            };
        };
        let (bytes, content_type) =
            match ctx.client.get_bytes(&format!("/api/v1/loot/{loot_id}")).await {
                Ok(value) => value,
                Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
            };
        let mime_type = match resolve_image_mime(&content_type, &bytes) {
            Ok(value) => value,
            Err(error) => return WriteOutcome { result: Err(error), dispatched: true },
        };
        WriteOutcome {
            result: Ok(ToolData::with_image(
                json!({
                    "task_id": task_id,
                    "request_id": format!("{request_id:X}"),
                    "loot_id": loot_id,
                    "mime_type": mime_type,
                    "size_bytes": bytes.len(),
                    "loot": loot,
                }),
                ToolImage { data: bytes, mime_type },
            )),
            dispatched: true,
        }
    })
    .await
}

/// 轮询任务状态直到拿到 `request_id`。
async fn wait_for_request_id(
    client: &TeamserverClient,
    agent_id: &str,
    task_id: &str,
    timeout_secs: u64,
) -> Result<u32, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let path = format!("/api/v1/agents/{agent_id}/task-status");
    let query: Vec<(&str, String)> = vec![("task_id", task_id.to_owned())];
    let mut last_lifecycle = String::new();
    loop {
        let status = client.get_json(&path, &query).await?;
        if let Some(id) = status.get("request_id").and_then(Value::as_u64) {
            if let Ok(id) = u32::try_from(id) {
                return Ok(id);
            }
        }
        if let Some(lifecycle) = status.get("lifecycle").and_then(Value::as_str) {
            if lifecycle != last_lifecycle {
                tracing::info!(task_id, lifecycle, "任务状态变化");
                last_lifecycle = lifecycle.to_owned();
            }
        }
        if Instant::now() >= deadline {
            return Err(ToolError::new(
                ErrorCode::Timeout,
                format!("等待任务 {task_id} 分配 request_id 超时（{timeout_secs} 秒）"),
            ));
        }
        sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
    }
}

/// 判断 loot 元数据里的 request_id 是否等于目标值（按十六进制比较）。
fn request_id_matches(metadata: &Value, request_id: u32) -> bool {
    match metadata.get("request_id") {
        Some(Value::String(text)) => {
            let digits = text.trim().trim_start_matches("0x").trim_start_matches("0X");
            u32::from_str_radix(digits, 16).ok() == Some(request_id)
        }
        Some(Value::Number(number)) => number.as_u64() == Some(u64::from(request_id)),
        _ => false,
    }
}

/// 决定截图的 MIME：先看魔数，再看声明的 Content-Type，都不成立就报不支持。
fn resolve_image_mime(content_type: &str, bytes: &[u8]) -> Result<String, ToolError> {
    /// PNG 文件头。
    const PNG_MAGIC: [u8; 4] = [0x89, 0x50, 0x4E, 0x47];
    /// BMP 文件头。
    const BMP_MAGIC: [u8; 2] = [0x42, 0x4D];
    if bytes.starts_with(&PNG_MAGIC) {
        return Ok("image/png".to_owned());
    }
    if bytes.starts_with(&BMP_MAGIC) {
        return Ok("image/bmp".to_owned());
    }
    let declared = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if declared.starts_with("image/") {
        return Ok(declared);
    }
    Err(ToolError::new(
        ErrorCode::Unsupported,
        "截图返回的字节既不是 PNG 也不是 BMP，且没有有效的 image/* Content-Type",
    ))
}

/// `agent_kill`：高危，必须先精确确认 agent ID，再走 danger 审批。
async fn agent_kill(ctx: &ToolContext<'_>, args: &mut Args<'_>) -> Result<ToolData, ToolError> {
    let agent_id = args.required_agent_id()?;
    let confirm_agent_id = args.required_agent_id_field("confirm_agent_id")?;
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    if confirm_agent_id != agent_id {
        return Err(ToolError::invalid_args(format!(
            "confirm_agent_id {confirm_agent_id:?} 与 agent_id {agent_id:?} 不一致；\
             高危操作必须在第一次调用时就精确确认目标，本次未创建审批"
        )));
    }

    let plan = WritePlan {
        tool: TOOL_AGENT_KILL,
        risk: RiskLevel::Danger,
        args: raw,
        summary: format!("终止并注销 agent {agent_id}"),
        agent_id: Some(agent_id.clone()),
        target: Some(agent_id.clone()),
    };

    let target_agent = agent_id.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let query: Vec<(&str, String)> =
            vec![("force", "false".to_owned()), ("deregister_only", "false".to_owned())];
        let path = format!("/api/v1/agents/{target_agent}");
        match ctx.client.delete_json(&path, &query).await {
            Ok(value) => WriteOutcome {
                result: Ok(ToolData::plain(json!({
                    "agent_id": target_agent,
                    "result": value,
                }))),
                dispatched: true,
            },
            Err(error) => first_call_failed(error),
        }
    })
    .await
}

/// `listener_control`：启动为 confirm，停止为 danger。
async fn listener_control(
    ctx: &ToolContext<'_>,
    args: &mut Args<'_>,
) -> Result<ToolData, ToolError> {
    let name = args.required_str("name")?;
    validate_listener_name(&name)?;
    let action = args.required_str("action")?.trim().to_ascii_lowercase();
    if action != "start" && action != "stop" {
        return Err(ToolError::invalid_args(format!(
            "参数 action 只能是 start 或 stop，收到 {action:?}"
        )));
    }
    let consent = args.take_consent()?;
    let raw = args.original().clone();
    args.finish()?;

    let stopping = action == "stop";
    let plan = WritePlan {
        tool: TOOL_LISTENER_CONTROL,
        risk: if stopping { RiskLevel::Danger } else { RiskLevel::Confirm },
        args: raw,
        summary: format!("{}监听器 {name}", if stopping { "停止" } else { "启动" }),
        agent_id: None,
        target: stopping.then(|| name.clone()),
    };

    let target_name = name.clone();
    let target_action = action.clone();
    run_write_tool(ctx, plan, consent, move || async move {
        let path = format!("/api/v1/listeners/{target_name}/{target_action}");
        match ctx.client.put_json(&path).await {
            Ok(value) => WriteOutcome {
                result: Ok(ToolData::plain(json!({
                    "name": target_name,
                    "action": target_action,
                    "listener": value,
                }))),
                dispatched: true,
            },
            Err(error) => first_call_failed(error),
        }
    })
    .await
}

/// 监听器名只允许字母、数字、点、下划线与连字符，顺带堵死路径穿越。
fn validate_listener_name(name: &str) -> Result<(), ToolError> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || matches!(value, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(ToolError::invalid_args(format!(
            "监听器名 {name:?} 非法：只允许字母、数字、点、下划线与连字符"
        )))
    }
}
/// 参数读取器：按 key 逐个取走参数，最后要求“一个都不剩”。
///
/// 剩余参数非空即报 `INVALID_ARGS`：不做任何参数透传，模型多写一个字段
/// 往往说明它对工具能力的理解跑偏了，应当立刻纠正。
struct Args<'a> {
    /// 请求里的工具名，仅用于错误信息。
    tool: &'a str,
    /// 原始参数快照，用于计算审批哈希与落盘核对。
    original: Map<String, Value>,
    /// 尚未消费的参数。
    rest: Map<String, Value>,
}

impl<'a> Args<'a> {
    /// 复制一份参数表，避免修改调用方的对象。
    fn new(tool: &'a str, arguments: Option<&Map<String, Value>>) -> Self {
        let original = arguments.cloned().unwrap_or_default();
        Self { tool, rest: original.clone(), original }
    }

    /// 原始参数快照；写工具用它算哈希。
    fn original(&self) -> &Map<String, Value> {
        &self.original
    }

    /// 取走一个参数。显式 `null` 视同没传，避免客户端把可选参数写成 null 时报类型错。
    fn take(&mut self, key: &str) -> Option<Value> {
        match self.rest.remove(key) {
            Some(Value::Null) | None => None,
            Some(value) => Some(value),
        }
    }

    /// 取可选字符串。
    fn optional_str(&mut self, key: &str) -> Result<Option<String>, ToolError> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(other) => Err(self.type_error(key, "字符串", &other)),
        }
    }

    /// 取可选布尔值；同时接受 `"true"` / `"false"` 这类字符串写法。
    fn optional_bool(&mut self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.take(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(value)),
            Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(Some(true)),
                "false" | "0" | "no" => Ok(Some(false)),
                _ => Err(self.type_error(key, "布尔值", &Value::String(text))),
            },
            Some(other) => Err(self.type_error(key, "布尔值", &other)),
        }
    }

    /// 取可选非负整数，并检查范围。
    ///
    /// 同时接受数字和“数字字符串”，因为部分 MCP 宿主会把所有参数都序列化成字符串。
    fn optional_u64(&mut self, key: &str, min: u64, max: u64) -> Result<Option<u64>, ToolError> {
        let Some(value) = self.take(key) else {
            return Ok(None);
        };
        let parsed = match &value {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => text.trim().parse::<u64>().ok(),
            _ => None,
        };
        let Some(number) = parsed else {
            return Err(self.type_error(key, "非负整数", &value));
        };
        if number < min || number > max {
            return Err(self.invalid(format!("参数 {key} 超出范围 [{min}, {max}]，收到 {number}")));
        }
        Ok(Some(number))
    }

    /// 取 `status` 过滤条件：`all` / `active` / `inactive`。
    fn optional_status(&mut self) -> Result<Option<bool>, ToolError> {
        match self.optional_str("status")? {
            None => Ok(None),
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "all" => Ok(None),
                "active" => Ok(Some(true)),
                "inactive" => Ok(Some(false)),
                other => Err(self.invalid(format!(
                    "参数 status 只能是 active / inactive / all，收到 {other:?}"
                ))),
            },
        }
    }

    /// 取必填且非空白的字符串。
    fn required_str(&mut self, key: &str) -> Result<String, ToolError> {
        let Some(value) = self.optional_str(key)? else {
            return Err(self.invalid(format!("缺少必填参数 {key}")));
        };
        if value.trim().is_empty() {
            return Err(self.invalid(format!("参数 {key} 不能为空")));
        }
        Ok(value)
    }

    /// 取必填命令，并限制字符数。
    fn required_command(&mut self) -> Result<String, ToolError> {
        let command = self.required_str("command")?;
        let chars = command.chars().count();
        if chars > MAX_COMMAND_CHARS {
            return Err(
                self.invalid(format!("命令有 {chars} 个字符，超过上限 {MAX_COMMAND_CHARS}"))
            );
        }
        Ok(command)
    }

    /// 取必填的 `agent_id`。
    fn required_agent_id(&mut self) -> Result<String, ToolError> {
        self.required_agent_id_field("agent_id")
    }

    /// 取一个“agent ID 形状”的必填字段（`agent_id` 或 `confirm_agent_id`）。
    ///
    /// 数字按十进制文本处理，之后仍按十六进制校验，与 teamserver 的解释保持一致。
    /// 两个字段共用同一套解析，避免 schema 写了 `["string", "integer"]` 而实现只认字符串。
    fn required_agent_id_field(&mut self, key: &str) -> Result<String, ToolError> {
        let Some(value) = self.take(key) else {
            return Err(self.invalid(format!("缺少必填参数 {key}")));
        };
        let raw = match &value {
            Value::String(text) => text.clone(),
            Value::Number(number) => match number.as_u64() {
                Some(number) => number.to_string(),
                None => {
                    return Err(self.type_error(key, "非负整数或字符串", &value));
                }
            },
            _ => return Err(self.type_error(key, "非负整数或字符串", &value)),
        };
        validate_agent_id(&raw)
    }

    /// 取一次性审批凭据；两个字段必须同时出现或同时省略。
    fn take_consent(&mut self) -> Result<Option<Consent>, ToolError> {
        let token = self
            .optional_str(CONSENT_TOKEN_FIELD)?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let approval_id = self
            .optional_str(APPROVAL_ID_FIELD)?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        match (token, approval_id) {
            (None, None) => Ok(None),
            (Some(token), Some(approval_id)) => Ok(Some(Consent { approval_id, token })),
            _ => Err(self.invalid("consent_token 与 approval_id 必须同时提供，或同时省略")),
        }
    }

    /// 结束参数解析：还有剩余参数就是未知参数。
    ///
    /// 显式 `null` 视同“没传”：客户端常把可选参数统一写成 `null`，
    /// 这种写法不应触发“未知参数”。其他值一律按未知参数拒绝。
    fn finish(&mut self) -> Result<(), ToolError> {
        self.rest.retain(|_, value| !value.is_null());
        if self.rest.is_empty() {
            return Ok(());
        }
        let mut names: Vec<&str> = self.rest.keys().map(String::as_str).collect();
        names.sort_unstable();
        Err(self.invalid(format!("不支持参数：{}", names.join(", "))))
    }

    /// 拼一条带工具名前缀的参数错误。
    fn invalid(&self, message: impl Into<String>) -> ToolError {
        ToolError::invalid_args(format!("工具 {}：{}", self.tool, message.into()))
    }

    /// 拼一条类型错误。
    fn type_error(&self, key: &str, expected: &str, value: &Value) -> ToolError {
        self.invalid(format!("参数 {key} 必须是{expected}，收到 {}", describe_json(value)))
    }
}

/// 把任意 JSON 值压成一小段可读文本，避免错误信息被大对象撑爆。
fn describe_json(value: &Value) -> String {
    /// 错误信息里单个值的最大展示字符数。
    const MAX_PREVIEW_CHARS: usize = 60;
    let text = value.to_string();
    if text.chars().count() <= MAX_PREVIEW_CHARS {
        return text;
    }
    let mut preview: String = text.chars().take(MAX_PREVIEW_CHARS).collect();
    preview.push('…');
    preview
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个参数读取器，工具名用真实注册名。
    fn make_args(tool: &'static str, raw: Value) -> Args<'static> {
        let map = raw.as_object().cloned().expect("测试参数必须是对象");
        Args::new(tool, Some(&map))
    }

    #[test]
    fn definitions_expose_thirteen_tools_in_order() {
        let names: Vec<&str> = definitions().iter().map(|definition| definition.name).collect();
        assert_eq!(
            names,
            vec![
                TOOL_SMARTLINK_STATUS,
                TOOL_AGENT_LIST,
                TOOL_AGENT_SHOW,
                TOOL_AGENT_OUTPUT,
                TOOL_AUDIT_LIST,
                TOOL_APPROVAL_STATUS,
                TOOL_RESULT_READ,
                TOOL_AGENT_EXEC,
                TOOL_FILE_UPLOAD,
                TOOL_FILE_DOWNLOAD,
                TOOL_SCREENSHOT,
                TOOL_AGENT_KILL,
                TOOL_LISTENER_CONTROL,
            ]
        );
    }

    /// 去掉所有 `description`，只保留结构与约束，便于做稳定的 schema 快照。
    fn schema_shape(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(key, _)| key.as_str() != "description")
                    .map(|(key, nested)| (key.clone(), schema_shape(nested)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(schema_shape).collect()),
            other => other.clone(),
        }
    }

    /// 取指定工具的 schema 结构快照。
    fn schema_snapshot(name: &str) -> Value {
        let definition = definitions()
            .into_iter()
            .find(|definition| definition.name == name)
            .unwrap_or_else(|| panic!("工具 {name} 必须有定义"));
        schema_shape(&definition.input_schema)
    }

    #[test]
    fn write_tool_schema_snapshots_match_appendix_a() {
        // 三个写工具的入参是公开契约（附录 A.2）：结构、必填项、边界值一起钉住，
        // 改 schema 时测试会失败，避免代码与文档悄悄分叉。
        assert_eq!(
            schema_snapshot(TOOL_AGENT_EXEC),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": { "type": ["string", "integer"] },
                    "command": { "type": "string", "maxLength": MAX_COMMAND_CHARS },
                    "wait": { "type": "boolean" },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TASK_TIMEOUT_SECS
                    },
                    "consent_token": { "type": "string" },
                    "approval_id": { "type": "string" }
                },
                "required": ["agent_id", "command"]
            })
        );
        assert_eq!(
            schema_snapshot(TOOL_FILE_UPLOAD),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": { "type": ["string", "integer"] },
                    "source_path": { "type": "string" },
                    "source_glob": { "type": "string" },
                    "remote_path": { "type": "string" },
                    "consent_token": { "type": "string" },
                    "approval_id": { "type": "string" }
                },
                "required": ["agent_id", "remote_path"]
            })
        );
        assert_eq!(
            schema_snapshot(TOOL_FILE_DOWNLOAD),
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "agent_id": { "type": ["string", "integer"] },
                    "remote_path": { "type": "string" },
                    "target_path": { "type": "string" },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TASK_TIMEOUT_SECS
                    },
                    "consent_token": { "type": "string" },
                    "approval_id": { "type": "string" }
                },
                "required": ["agent_id", "remote_path"]
            })
        );
    }

    #[test]
    fn upload_source_selection_rejects_path_and_glob_together() {
        // 两个都给说明模型没想清楚要传哪个文件，替它选等于猜。
        let error = select_upload_source(Some("a.bin".to_owned()), Some("*.bin".to_owned()))
            .expect_err("同时提供必须拒绝");
        assert_eq!(error.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn upload_source_selection_rejects_missing_or_blank_values() {
        let missing = select_upload_source(None, None).expect_err("一个都不给必须拒绝");
        assert_eq!(missing.code, ErrorCode::InvalidArgs);
        // 空白串不能当成合法文件名，否则可能被拼成工作区根目录。
        let blank_path =
            select_upload_source(Some("   ".to_owned()), None).expect_err("空白路径必须拒绝");
        assert_eq!(blank_path.code, ErrorCode::InvalidArgs);
        let blank_glob =
            select_upload_source(None, Some("\t".to_owned())).expect_err("空白 glob 必须拒绝");
        assert_eq!(blank_glob.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn upload_source_selection_keeps_the_single_provided_form() {
        assert_eq!(
            select_upload_source(Some("logs/a.log".to_owned()), None).expect("路径形式"),
            UploadSource::Path("logs/a.log".to_owned())
        );
        assert_eq!(
            select_upload_source(None, Some("logs/*.log".to_owned())).expect("glob 形式"),
            UploadSource::Glob("logs/*.log".to_owned())
        );
    }

    #[test]
    fn glob_errors_map_to_invalid_args_except_unavailable_workspace() {
        // 模式写错是调用方问题，可以修正后重试。
        let invalid = glob_violation_to_tool_error(GlobError::PatternTooLong { limit: 512 });
        assert_eq!(invalid.code, ErrorCode::InvalidArgs);
        // 根目录不可用是环境问题，重试同一个模式也不会成功。
        let denied = glob_violation_to_tool_error(GlobError::WorkspaceUnavailable {
            path: "/missing".to_owned(),
        });
        assert_eq!(denied.code, ErrorCode::PolicyDenied);
    }

    /// 建一个临时结果库；`TempDir` 必须由调用方保活。
    fn temp_store() -> (tempfile::TempDir, ResultStore) {
        let dir = tempfile::TempDir::new().expect("临时目录");
        let store = ResultStore::new(dir.path().join("results"));
        (dir, store)
    }

    #[test]
    fn megabyte_tool_output_is_replaced_by_a_handle_envelope() {
        // 验收标准：≥1 MB 的工具输出不进上下文，模型只拿到句柄与摘要。
        let (_dir, store) = temp_store();
        let body = "x".repeat(1024 * 1024);
        let payload = json!({ "items": [body] });
        let expected_bytes = serde_json::to_vec(&payload).unwrap().len() as u64;
        let data = ToolData::plain(payload);

        let externalized = externalize_if_large(&store, TOOL_AGENT_OUTPUT, data).unwrap();
        assert!(externalized.image.is_none());
        assert!(externalized.data.get("items").is_none(), "正文不能留在上下文里");
        assert_eq!(externalized.data["bytes"], expected_bytes);
        assert_eq!(externalized.data["original_bytes"], expected_bytes);
        let handle = externalized.data["result_handle"].as_str().expect("必须给出句柄");
        assert!(handle.starts_with(crate::result::RESULT_HANDLE_PREFIX));
        assert!(
            serde_json::to_vec(&externalized.data).unwrap().len() < INLINE_MAX_BYTES,
            "句柄信封必须远小于内联上限"
        );

        // 句柄能读回原文，证明外置没有丢数据。
        let page = store.read(handle, 0, MAX_PAGE_BYTES, ReadMode::Bytes, "tester").unwrap();
        assert_eq!(page.total_bytes, expected_bytes);
        assert!(page.content.contains('x'));
    }

    #[test]
    fn small_tool_output_stays_inline() {
        let (_dir, store) = temp_store();
        let data = ToolData::plain(json!({ "agents": [] }));
        let kept = externalize_if_large(&store, TOOL_AGENT_LIST, data).unwrap();
        assert!(kept.data.get("result_handle").is_none());
        assert_eq!(kept.data["agents"], json!([]));
    }

    #[test]
    fn result_read_pages_and_images_are_never_externalized() {
        let (_dir, store) = temp_store();
        let page = "y".repeat(16 * 1024);

        let inline = externalize_if_large(
            &store,
            TOOL_RESULT_READ,
            ToolData::plain(json!({ "content": page })),
        )
        .unwrap();
        assert!(inline.data.get("result_handle").is_none(), "result_read 不能再外置");

        let image = ToolData::with_image(
            json!({ "note": "z".repeat(32 * 1024) }),
            ToolImage { data: vec![0u8; 32 * 1024], mime_type: "image/png".to_owned() },
        );
        let kept = externalize_if_large(&store, TOOL_SCREENSHOT, image).unwrap();
        assert!(kept.data.get("result_handle").is_none(), "图片结果不走外置");
        assert!(kept.image.is_some());
    }

    #[test]
    fn result_read_is_read_only_and_never_needs_a_consent_token() {
        // 结果回读是本地只读操作：既不改变 teamserver 状态，也不进审批流程。
        let policy = policy::policy_for(TOOL_RESULT_READ).expect("result_read 必须有策略");
        assert_eq!(policy.risk, RiskLevel::Read);
        assert!(policy.read_only);

        let definition = definitions()
            .into_iter()
            .find(|definition| definition.name == TOOL_RESULT_READ)
            .expect("result_read 必须出现在工具定义里");
        assert!(definition.description.starts_with("只读"));
        assert!(
            definition.input_schema["properties"]["consent_token"].is_null(),
            "只读工具不应接受 consent_token"
        );
        assert_eq!(definition.input_schema["required"], json!(["handle"]));
    }

    #[test]
    fn read_tools_say_read_only_and_write_tools_say_approval_required() {
        for definition in definitions() {
            let policy = policy::policy_for(definition.name)
                .unwrap_or_else(|| panic!("工具 {} 缺少策略条目", definition.name));
            assert_eq!(
                definition.input_schema["additionalProperties"], false,
                "工具 {} 不允许透传参数",
                definition.name
            );
            if policy.read_only {
                assert!(
                    definition.description.starts_with("只读"),
                    "只读工具 {} 的描述必须以“只读”开头",
                    definition.name
                );
            } else {
                assert!(
                    definition.description.contains("需要人工审批"),
                    "写工具 {} 的描述必须写明需要人工审批",
                    definition.name
                );
            }
        }
    }

    #[test]
    fn success_envelope_carries_null_image_when_there_is_none() {
        let success = ToolSuccess {
            data: json!({"items": [], "total": 0}),
            meta: ToolMeta { duration_ms: 12, truncated: false, next_cursor: None },
            image: None,
        };
        let envelope = success_envelope(TOOL_AGENT_LIST, &success);
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["tool"], TOOL_AGENT_LIST);
        assert_eq!(envelope["data"]["total"], 0);
        assert_eq!(envelope["meta"]["duration_ms"], 12);
        assert_eq!(envelope["meta"]["truncated"], false);
        assert!(envelope["meta"]["next_cursor"].is_null());
        assert!(envelope["image"].is_null());
    }

    #[test]
    fn success_envelope_reports_image_metadata_without_the_bytes() {
        let image =
            ToolImage { data: vec![0x89, 0x50, 0x4E, 0x47], mime_type: "image/png".to_owned() };
        let success = ToolSuccess {
            data: json!({"loot_id": "abc"}),
            meta: ToolMeta { duration_ms: 3, truncated: false, next_cursor: None },
            image: Some(image),
        };
        let envelope = success_envelope(TOOL_SCREENSHOT, &success);
        assert_eq!(envelope["image"]["mime_type"], "image/png");
        assert_eq!(envelope["image"]["size_bytes"], 4);
        assert!(envelope.get("image_bytes").is_none());
    }

    #[test]
    fn error_envelope_matches_contract() {
        let envelope = error_envelope(TOOL_AGENT_SHOW, &ToolError::invalid_args("缺少参数"));
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["tool"], TOOL_AGENT_SHOW);
        assert_eq!(envelope["error"]["code"], "INVALID_ARGS");
        assert_eq!(envelope["error"]["retryable"], false);
        assert!(envelope["error"]["message"].as_str().unwrap().contains("缺少参数"));
    }

    #[test]
    fn validate_agent_id_accepts_hex_forms() {
        assert_eq!(validate_agent_id("1f").unwrap(), "1f");
        assert_eq!(validate_agent_id("0x1F").unwrap(), "0x1F");
        assert_eq!(validate_agent_id("  0X0a  ").unwrap(), "0X0a");
        assert_eq!(validate_agent_id("256").unwrap(), "256");
        assert_eq!(validate_agent_id("ffffffff").unwrap(), "ffffffff");
    }

    #[test]
    fn validate_agent_id_rejects_bad_values() {
        for raw in ["", "   ", "0x", "xyz", "100000000", "-1", "1 2"] {
            let error = validate_agent_id(raw).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "输入 {raw:?} 应当被拒绝");
        }
    }

    #[test]
    fn download_name_accepts_single_relative_file_name() {
        assert_eq!(validate_download_name("report.txt").unwrap(), "report.txt");
        assert_eq!(validate_download_name("  a.bin  ").unwrap(), "a.bin");
    }

    #[test]
    fn download_name_rejects_paths_and_traversal() {
        for raw in ["", "   ", "../x", "a/b", "a\\b", "/etc/passwd", "C:\\x", "..", "."] {
            let error = validate_download_name(raw).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "输入 {raw:?} 应当被拒绝");
        }
    }

    #[test]
    fn default_download_name_strips_both_separators() {
        assert_eq!(default_download_name("C:\\a\\b.txt"), "b.txt");
        assert_eq!(default_download_name("/tmp/x/report.pdf"), "report.pdf");
        assert_eq!(default_download_name("plain.bin"), "plain.bin");
        assert_eq!(default_download_name("dir/"), "dir");
    }

    #[test]
    fn listener_names_are_restricted_to_safe_characters() {
        for name in ["http-1", "dns_2", "a.b", "LISTENER"] {
            assert!(validate_listener_name(name).is_ok(), "{name:?} 应当合法");
        }
        for name in ["", "../x", "a/b", "a b", "a\\b"] {
            let error = validate_listener_name(name).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "{name:?} 应当被拒绝");
        }
    }

    #[test]
    fn dangerous_commands_are_detected_case_insensitively() {
        assert!(is_dangerous_command("rm -rf /"));
        assert!(is_dangerous_command("SHUTDOWN /s /t 0"));
        assert!(is_dangerous_command("wevtutil cl Security"));
        assert!(is_dangerous_command("reg delete HKLM\\Software\\X /f"));
        assert!(!is_dangerous_command("whoami"));
        assert!(!is_dangerous_command("dir C:\\Users"));
    }

    #[test]
    fn risk_summary_names_intent_and_highest_severity() {
        let assessment = command_risk::assess("rm -rf /");
        let summary = command_risk_summary(&assessment);
        assert!(summary.contains("意图=destructive"), "{summary}");
        assert!(summary.contains("最高风险=critical"), "{summary}");
        assert!(summary.contains("destructive_pattern"), "{summary}");
    }

    #[test]
    fn risk_summary_for_plain_read_only_command_has_no_signal_section() {
        let assessment = command_risk::assess("ls -la");
        assert!(assessment.findings.is_empty(), "只读命令不应有风险信号");
        let summary = command_risk_summary(&assessment);
        assert_eq!(summary, "意图=read_only；最高风险=none");
    }

    #[test]
    fn output_matches_task_by_task_id_or_hex_request_id() {
        assert!(output_matches_task(&json!({"task_id": "abc"}), "abc"));
        assert!(output_matches_task(&json!({"request_id": 15}), "0x0f"));
        assert!(output_matches_task(&json!({"request_id": 15}), "f"));
        assert!(!output_matches_task(&json!({"task_id": "abc"}), "abd"));
        assert!(!output_matches_task(&json!({"request_id": 15}), "zz"));
        assert!(!output_matches_task(&json!({}), "0x0f"));
    }

    #[test]
    fn request_id_matches_both_string_hex_and_number() {
        assert!(request_id_matches(&json!({"request_id": "0F"}), 15));
        assert!(request_id_matches(&json!({"request_id": "0x0f"}), 15));
        assert!(request_id_matches(&json!({"request_id": 15}), 15));
        assert!(!request_id_matches(&json!({"request_id": 16}), 15));
        assert!(!request_id_matches(&json!({"request_id": "xyz"}), 15));
        assert!(!request_id_matches(&json!({}), 15));
    }

    #[test]
    fn image_mime_prefers_magic_bytes_over_content_type() {
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A];
        let bmp = [0x42, 0x4D, 0x36, 0x00];
        assert_eq!(resolve_image_mime("application/octet-stream", &png).unwrap(), "image/png");
        assert_eq!(resolve_image_mime("image/jpeg", &png).unwrap(), "image/png");
        assert_eq!(resolve_image_mime("", &bmp).unwrap(), "image/bmp");
        assert_eq!(
            resolve_image_mime("image/jpeg; charset=binary", b"not-an-image").unwrap(),
            "image/jpeg"
        );
    }

    #[test]
    fn image_mime_rejects_non_image_payloads() {
        let error = resolve_image_mime("text/plain", b"hello").unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        let error = resolve_image_mime("", b"").unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
    }

    #[test]
    fn consent_requires_both_fields_together() {
        let mut args = make_args(TOOL_AGENT_EXEC, json!({CONSENT_TOKEN_FIELD: "tok"}));
        assert_eq!(args.take_consent().unwrap_err().code, ErrorCode::InvalidArgs);

        let mut args = make_args(TOOL_AGENT_EXEC, json!({APPROVAL_ID_FIELD: "id"}));
        assert_eq!(args.take_consent().unwrap_err().code, ErrorCode::InvalidArgs);

        let mut args = make_args(
            TOOL_AGENT_EXEC,
            json!({CONSENT_TOKEN_FIELD: " tok ", APPROVAL_ID_FIELD: " id "}),
        );
        let consent = args.take_consent().unwrap().expect("两个字段齐全应当解析成功");
        assert_eq!(consent.token, "tok");
        assert_eq!(consent.approval_id, "id");
    }

    #[test]
    fn consent_is_optional() {
        let mut args = make_args(TOOL_AGENT_EXEC, json!({}));
        assert!(args.take_consent().unwrap().is_none());
    }

    #[test]
    fn required_command_enforces_length_limit() {
        let mut args =
            make_args(TOOL_AGENT_EXEC, json!({"command": "x".repeat(MAX_COMMAND_CHARS + 1)}));
        assert_eq!(args.required_command().unwrap_err().code, ErrorCode::InvalidArgs);

        let mut args = make_args(TOOL_AGENT_EXEC, json!({"command": "   "}));
        assert_eq!(args.required_command().unwrap_err().code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn unknown_argument_is_rejected() {
        let error = make_args(TOOL_AGENT_LIST, json!({"filter": "x"})).finish().unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("filter"));
    }

    #[test]
    fn null_argument_counts_as_absent() {
        make_args(TOOL_AGENT_LIST, json!({"limit": null})).finish().unwrap();
    }

    #[test]
    fn limit_range_is_enforced() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": 0}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );

        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": MAX_PAGE_LIMIT + 1}));
        assert_eq!(
            args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap_err().code,
            ErrorCode::InvalidArgs
        );
    }

    #[test]
    fn numeric_strings_are_accepted() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"limit": "25"}));
        assert_eq!(args.optional_u64("limit", 1, MAX_PAGE_LIMIT).unwrap(), Some(25));
    }

    #[test]
    fn status_filter_accepts_known_values() {
        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "ACTIVE"}));
        assert_eq!(args.optional_status().unwrap(), Some(true));

        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "all"}));
        assert_eq!(args.optional_status().unwrap(), None);

        let mut args = make_args(TOOL_AGENT_LIST, json!({"status": "ghost"}));
        assert_eq!(args.optional_status().unwrap_err().code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn agent_id_accepts_integer_and_string() {
        let mut args = make_args(TOOL_AGENT_SHOW, json!({"agent_id": 31}));
        assert_eq!(args.required_agent_id().unwrap(), "31");

        let mut args = make_args(TOOL_AGENT_SHOW, json!({"agent_id": "0x1f"}));
        assert_eq!(args.required_agent_id().unwrap(), "0x1f");
    }

    #[test]
    fn agent_id_is_required() {
        let mut args = make_args(TOOL_AGENT_SHOW, json!({}));
        let error = args.required_agent_id().unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("agent_id"));
    }

    #[test]
    fn confirm_agent_id_accepts_integers_like_agent_id() {
        // schema 声明 confirm_agent_id 接受 string 或 integer，实现必须一致。
        let mut args = make_args(TOOL_AGENT_KILL, json!({"confirm_agent_id": 42}));
        assert_eq!(args.required_agent_id_field("confirm_agent_id").unwrap(), "42");

        let mut args = make_args(TOOL_AGENT_KILL, json!({"confirm_agent_id": "0x2a"}));
        assert_eq!(args.required_agent_id_field("confirm_agent_id").unwrap(), "0x2a");

        let mut args = make_args(TOOL_AGENT_KILL, json!({"confirm_agent_id": true}));
        let error = args.required_agent_id_field("confirm_agent_id").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
        assert!(error.message.contains("confirm_agent_id"));

        let mut args = make_args(TOOL_AGENT_KILL, json!({}));
        let error = args.required_agent_id_field("confirm_agent_id").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgs);
    }

    #[test]
    fn describe_json_truncates_long_values() {
        let long = json!({"a": "x".repeat(200)});
        let preview = describe_json(&long);
        assert!(preview.chars().count() <= 61);
        assert!(preview.ends_with('…'));
    }
}
