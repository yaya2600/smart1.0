//! 单进程内部工具集：工具定义、参数读取与共享上下文。
//!
//! 本模块从原 teamserver `ai/tools/mod.rs` 迁入，只保留单用户形态：
//! 不再有 RBAC、角色门禁和凭据借用——工具执行层直接持有 `Arc<Core>`，
//! 由各工具子模块按需调用核心命令。
//!
//! 工具面固定 44 个：4 个 agent / listener 动作、1 个通用核心命令通道、
//! 4 个本机工作区工具、1 个结果回读、1 个读屏、1 个固定流程执行、3 个长期记忆、
//! 1 个知识库检索别名、14 个远程目标 / 会话动作（含 3 个 RDP 图形桌面动作）、
//! 6 个 SFTP 文件动作（列 / 读 / 写 / 建目录 / 删 / 重命名）、
//! 4 个 MCP 服务器管理、4 个 skill 管理（列 / 读 / 写 / 删）。

use std::sync::Arc;

use serde_json::{Value, json};

use self::runtime::CoreDispatch;
use super::types::{ToolDefinition, ToolError, ToolOutcome};
use crate::mcp::{McpHub, config::MCP_TOOL_PREFIX};

pub mod api;
/// `smartlink_api`：SmartLink 会话命令通用通道。
mod definitions;
/// `agent_exec`：命令、脚本、截图。
pub mod exec;
/// `agent_kill`：注销 agent。
pub mod kill;
/// `listener_control`：启动或停止监听器。
pub mod listener;
/// memory_search / memory_write / memory_forget：长期记忆读写与遗忘。
pub mod memory;
/// 远程目标与会话：列出、一次性 exec、PTY 开读写改关、目标增删、关闭会话。
pub mod remote;
/// RDP 图形桌面：开会话 / 取帧 / 键鼠输入。
pub mod remote_rdp;
/// SFTP 文件：列目录 / 读 / 写 / 建目录 / 删 / 重命名（复用已有 SftpManager）。
pub mod remote_sftp;
/// 工具层与核心之间的单进程命令通道。
pub mod runtime;
mod scope;
/// screen_read：低频单帧读屏（缩放 + JPEG 压缩）。
pub mod screen;
/// skill_list / skill_read / skill_write / skill_delete：本地技能手册读写。
pub mod skill;
pub mod transfer;
/// 本机工作区：跑命令、读写与精确编辑文件。
pub mod workspace;
/// 工具名：执行命令或抓屏。
pub const TOOL_AGENT_EXEC: &str = "agent_exec";
/// 工具名：上传或下载文件。
pub const TOOL_FILE_TRANSFER: &str = "file_transfer";
/// 工具名：注销 agent。
pub const TOOL_AGENT_KILL: &str = "agent_kill";
/// 工具名：启停监听器。
pub const TOOL_LISTENER_CONTROL: &str = "listener_control";
/// 工具名：teamserver 会话命令通用通道。
pub const TOOL_SMARTLINK_API: &str = "smartlink_api";
/// 工具名：本机 shell 命令。
pub const TOOL_WORKSPACE_SHELL: &str = "workspace_shell";
/// 工具名：读取工作区文件。
pub const TOOL_WORKSPACE_READ: &str = "workspace_read_file";
/// 工具名：写入工作区文件。
pub const TOOL_WORKSPACE_WRITE: &str = "workspace_write_file";
/// 工具名：精确替换工作区文件内容。
pub const TOOL_WORKSPACE_EDIT: &str = "workspace_edit_file";
/// 工具名：分页回读被外置的大工具结果。
pub const TOOL_RESULT_READ: &str = "result_read";
/// 工具名：低频单帧读屏（五档感知阶梯，模型自选 rung）。
pub const TOOL_SCREEN_READ: &str = "screen_read";
/// 工具名：按固定步骤执行点击 / 输入 / 按键 / 等待，失败即停。
pub const TOOL_SCREEN_PLAN: &str = "screen_plan";
/// 工具名：检索长期记忆。
pub const TOOL_MEMORY_SEARCH: &str = "memory_search";
/// 工具名：写入长期记忆（同作用域同标题视为更新）。
pub const TOOL_MEMORY_WRITE: &str = "memory_write";
/// 工具名：遗忘一条记忆（按 id，或 scope + title 定位；软删可恢复）。
pub const TOOL_MEMORY_FORGET: &str = "memory_forget";
/// 工具名：混合检索本地知识库（关键词 + 符号 + 向量）。
pub const TOOL_KNOWLEDGE_SEARCH: &str = "knowledge_search";
/// 工具名：列出已保存的远程目标。
pub const TOOL_REMOTE_LIST: &str = "remote_list";
/// 工具名：在 SSH 目标上执行一条命令。
pub const TOOL_REMOTE_SSH_EXEC: &str = "remote_ssh_exec";
/// 工具名：列出进程内已打开的远程会话。
pub const TOOL_REMOTE_SESSION_LIST: &str = "remote_session_list";
/// 工具名：新增或更新远程目标（SSH / RDP）。
pub const TOOL_REMOTE_TARGET_UPSERT: &str = "remote_target_upsert";
/// 工具名：删除远程目标。
pub const TOOL_REMOTE_TARGET_DELETE: &str = "remote_target_delete";
/// 工具名：打开交互式 SSH PTY 会话。
pub const TOOL_REMOTE_SSH_OPEN: &str = "remote_ssh_open";
/// 工具名：从 SSH PTY 读取增量输出。
pub const TOOL_REMOTE_SSH_READ: &str = "remote_ssh_read";
/// 工具名：向 SSH PTY 写入数据。
pub const TOOL_REMOTE_SSH_WRITE: &str = "remote_ssh_write";
/// 工具名：调整 SSH PTY 窗口尺寸。
pub const TOOL_REMOTE_SSH_RESIZE: &str = "remote_ssh_resize";
/// 工具名：关闭 SSH PTY 会话。
pub const TOOL_REMOTE_SSH_CLOSE: &str = "remote_ssh_close";
/// 工具名：关闭任意协议的远程会话。
pub const TOOL_REMOTE_SESSION_CLOSE: &str = "remote_session_close";
/// 工具名：打开一条 RDP 图形桌面会话。
pub const TOOL_REMOTE_RDP_OPEN: &str = "remote_rdp_open";
/// 工具名：取 RDP 会话的最新一帧（peek，不消费界面的取帧游标）。
pub const TOOL_REMOTE_RDP_FRAME: &str = "remote_rdp_frame";
/// 工具名：向 RDP 会话批量投递键鼠事件。
pub const TOOL_REMOTE_RDP_INPUT: &str = "remote_rdp_input";
/// 工具名：列出远端目录。
pub const TOOL_REMOTE_SFTP_LIST: &str = "remote_sftp_list";
/// 工具名：按偏移读一段远端文件。
pub const TOOL_REMOTE_SFTP_READ: &str = "remote_sftp_read";
/// 工具名：按偏移写一段远端文件。
pub const TOOL_REMOTE_SFTP_WRITE: &str = "remote_sftp_write";
/// 工具名：新建远端目录。
pub const TOOL_REMOTE_SFTP_MKDIR: &str = "remote_sftp_mkdir";
/// 工具名：删除远端文件或目录。
pub const TOOL_REMOTE_SFTP_REMOVE: &str = "remote_sftp_remove";
/// 工具名：重命名 / 移动远端对象。
pub const TOOL_REMOTE_SFTP_RENAME: &str = "remote_sftp_rename";
/// 工具名：列出用户配置的外部 MCP 服务器与连接状态。
pub const TOOL_MCP_LIST_SERVERS: &str = "mcp_list_servers";
/// 工具名：新增或同名更新一台外部 MCP 服务器。
pub const TOOL_MCP_ADD_SERVER: &str = "mcp_add_server";
/// 工具名：移除一台外部 MCP 服务器并断开连接。
pub const TOOL_MCP_REMOVE_SERVER: &str = "mcp_remove_server";
/// 工具名：重连并刷新 MCP 服务器的工具清单。
pub const TOOL_MCP_REFRESH: &str = "mcp_refresh";

/// 参数名：一条完整 MCP 服务器配置对象。
const ARG_MCP_CONFIG: &str = "config";
/// 参数名：MCP 服务器名。
const ARG_MCP_NAME: &str = "name";
/// MCP 中枢未接入时的错误码；模型据此判断本次 run 没开 MCP。
const MCP_UNAVAILABLE_CODE: &str = "MCP_UNAVAILABLE";
/// MCP 中枢返回的错误串没带稳定错误码时的兜底码。
const MCP_ERROR_CODE: &str = "MCP_ERROR";
/// 展示态数组序列化失败的错误码。
const MCP_SERIALIZE_FAILED: &str = "SERIALIZE_FAILED";

/// 工具名：列出本地 skills（名称/描述/风险/大小）。
pub const TOOL_SKILL_LIST: &str = "skill_list";
/// 工具名：读取一个 skill 的完整 SKILL.md。
pub const TOOL_SKILL_READ: &str = "skill_read";
/// 工具名：新建或整文件覆盖一个 skill。
pub const TOOL_SKILL_WRITE: &str = "skill_write";
/// 工具名：删除一个 skill。
pub const TOOL_SKILL_DELETE: &str = "skill_delete";

/// 命令长度上限：8192 字符。
pub const MAX_COMMAND_CHARS: usize = 8192;
/// 单次上传上限：32 MiB；base64 后约 43 MiB，仍能塞进单请求。
pub const MAX_UPLOAD_BYTES: u64 = 32 * 1024 * 1024;
/// 默认等待秒数：60 秒，够普通命令返回。
pub const DEFAULT_TASK_TIMEOUT_SECS: u64 = 60;
/// 等待上限：10 分钟，防止模型把单次调用拖死。
pub const MAX_TASK_TIMEOUT_SECS: u64 = 600;
/// 下载默认等待秒数：120 秒，大文件走 loot 需要更久。
pub const DEFAULT_TRANSFER_TIMEOUT_SECS: u64 = 120;
/// 轮询间隔：500ms，与 agent 默认回连节奏匹配。
pub const POLL_INTERVAL_MS: u64 = 500;
/// 下载结果小于该值时内联返回 base64；超过则只落盘。
pub const DEFAULT_INLINE_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 单次 AI run 内允许的 `screen_read` 次数上限。
///
/// 读屏是低频动作：正常任务靠 `agent_exec` 拿 stdout，只有明确要求
/// 「看看屏幕」时才取一帧。20 次足够排查界面问题，又能防止模型陷入
/// 「截一帧 → 看不清 → 再截一帧」的循环，把上下文和链路都拖垮。
/// `remote_rdp_frame` 与它共用同一笔预算：两者都是一次视觉输入。
pub const MAX_SCREEN_READ_PER_RUN: usize = 20;

/// 知识库检索返回条数上限；与 kb 检索层硬上限一致，防止模型一次索要过多切片。
pub const MAX_KNOWLEDGE_TOP_K: u64 = 50;
/// 知识库检索返回正文的 token 预算上限。
pub const MAX_KNOWLEDGE_RESULT_TOKENS: usize = 4000;
/// 知识库检索语句的最长字符数。
pub const MAX_KNOWLEDGE_QUERY_CHARS: usize = 512;
/// 知识库检索可限定的来源数量上限。
pub const MAX_KNOWLEDGE_NAMESPACES: usize = 64;
/// 知识库检索语言过滤项数量上限。
pub const MAX_KNOWLEDGE_FILTER_LANGS: usize = 8;
/// 知识库检索路径前缀过滤的最长字符数。
pub const MAX_KNOWLEDGE_PATH_PREFIX_CHARS: usize = 512;

pub use self::definitions::definitions;
pub use self::scope::{ToolScope, definitions_for_scope, infer_tool_scope};

/// 一次工具调用的共享上下文。
///
/// 单用户形态下不再携带角色与凭据：发起者就是本机用户，工具只借用
/// 本 run 的记忆库与计数状态。字段只读或原子计数，可被同一 run 内
/// 所有工具调用共享。
pub struct ToolContext<'a> {
    /// 发起者标识，仅用于错误信息与日志关联（单用户下固定为 `local`）。
    pub operator: &'a str,
    /// `result_read` 默认分页字节数，来自 AI 配置。
    pub result_page_bytes: usize,
    /// 本 run 已发生的 `screen_read` 次数。
    ///
    /// 工具调用只拿到不可变引用，所以用原子计数；同一个 run 内所有工具
    /// 调用共享一个 `ToolContext`，计数才能覆盖整个 run 而不是单次调用。
    pub screen_reads: std::sync::atomic::AtomicUsize,
    /// 当前模型是否支持图片输入。
    ///
    /// `false` 时 `screen_read` 把截图写到工作区并只返回路径，不产生
    /// 图片内容块。默认 `true`：单测直调没有真实模型，保留完整图片链路
    /// 便于验证；只有 run 循环会按 provider 能力显式覆盖。
    pub vision: bool,
    /// 绑定给本 run 的记忆库；`None` 表示当前 run 没接数据库。
    ///
    /// 用借用而不是克隆：工具层不拥有存储，只借用调用方持有的句柄。
    pub memory: Option<&'a super::memory::MemoryStore>,
    /// 调用方注入的 run_id，作为 `run` 作用域的默认键。
    ///
    /// 模型通常不关心 run_id，让它自己拼只会拼错；由调用方注入更可靠。
    pub run_id: &'a str,
    /// 外部 MCP 客户端中枢；`None` 表示本次 run 没接 MCP。
    ///
    /// 用 `Arc` 而不是借用：`McpHub` 是进程内共享实例，生命周期不属于
    /// 单个 run，克隆引用计数就能让 `ToolContext` 继续按值传递。
    pub mcp: Option<Arc<McpHub>>,
}

impl<'a> ToolContext<'a> {
    /// 新建一份工具上下文，`screen_read` 计数从 0 开始。
    pub fn new(operator: &'a str, result_page_bytes: usize) -> Self {
        Self {
            operator,
            result_page_bytes,
            screen_reads: std::sync::atomic::AtomicUsize::new(0),
            vision: true,
            memory: None,
            run_id: "",
            mcp: None,
        }
    }

    /// 覆盖视觉能力开关，返回自身便于链式构造。
    pub fn with_vision(mut self, vision: bool) -> Self {
        self.vision = vision;
        self
    }

    /// 绑定记忆库与本次 run 的 ID，返回自身便于链式构造。
    ///
    /// `memory` 为 `None` 时记忆工具会明确报 `MEMORY_UNAVAILABLE`，
    /// 而不是静默返回空表——省得模型以为「确实没记过」。
    pub fn with_memory(
        mut self,
        memory: Option<&'a super::memory::MemoryStore>,
        run_id: &'a str,
    ) -> Self {
        self.memory = memory;
        self.run_id = run_id;
        self
    }

    /// 绑定外部 MCP 客户端中枢，返回自身便于链式构造。
    ///
    /// 传 `None` 时 `mcp__` 前缀的工具调用会明确报 `MCP_UNAVAILABLE`，
    /// 而不是静默返回空结果——省得模型以为「服务器确实没这个工具」。
    pub fn with_mcp(mut self, mcp: Option<Arc<McpHub>>) -> Self {
        self.mcp = mcp;
        self
    }
}
/// `smartlink_api` 中确认无副作用、可安全并发执行的只读命令白名单。
const READ_ONLY_API_COMMANDS: &[&str] = &[
    "status",
    "debug.server_logs",
    "paths",
    "agent.list",
    "agent.show",
    "agent.output",
    "agent.task_status",
    "agent.packet_ring",
    "agent.upload_status",
    "listener.list",
    "listener.show",
    "payload.list",
    "payload.job",
    "payload.capabilities",
    "loot.list",
    "loot.show",
    "loot.query",
    "credential.list",
    "credential.show",
    "job.list",
    "job.show",
    "transfer.list",
];

/// 判断一次工具调用是否属于纯只读、可安全并发执行的动作。
///
/// 写操作、命令执行、文件传输、外部 MCP 工具及消耗读屏预算的视觉动作
/// 一律按非只读处理，维持严格顺序执行。
#[must_use]
pub fn is_read_only(name: &str, args: &Value) -> bool {
    match name {
        TOOL_WORKSPACE_READ
        | TOOL_RESULT_READ
        | TOOL_MEMORY_SEARCH
        | TOOL_KNOWLEDGE_SEARCH
        | TOOL_REMOTE_LIST
        | TOOL_REMOTE_SESSION_LIST
        | TOOL_REMOTE_SSH_READ
        | TOOL_REMOTE_SFTP_LIST
        | TOOL_REMOTE_SFTP_READ
        | TOOL_MCP_LIST_SERVERS
        | TOOL_SKILL_LIST
        | TOOL_SKILL_READ => true,
        TOOL_SMARTLINK_API => args
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|cmd| READ_ONLY_API_COMMANDS.contains(&cmd)),
        _ => false,
    }
}

/// 按工具名分发一次工具调用。
///
/// 单用户形态下不再有角色门禁：宿主机 shell 与文件读写在同一个信任域内，
/// 与 GUI 本机操作等价。唯一的硬限制是读屏配额——读屏是低频动作，
/// 配额防止模型陷入「截一帧 → 看不清 → 再截一帧」的循环。
pub async fn call(
    core: &dyn CoreDispatch,
    context: &ToolContext<'_>,
    name: &str,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    // 读屏预算在参数校验之前占用：一次注定失败的尝试同样算一次读屏行为。
    if matches!(name, TOOL_SCREEN_READ | TOOL_REMOTE_RDP_FRAME) {
        take_screen_budget(context)?;
    }

    match name {
        TOOL_AGENT_EXEC => exec::run(core, args).await,
        TOOL_FILE_TRANSFER => transfer::run(core, args).await,
        TOOL_AGENT_KILL => kill::run(core, args).await,
        TOOL_LISTENER_CONTROL => listener::run(core, args).await,
        TOOL_SMARTLINK_API => api::run(core, args).await,
        TOOL_WORKSPACE_SHELL => workspace::run_shell(args).await,
        TOOL_WORKSPACE_READ => workspace::run_read(args).await,
        TOOL_WORKSPACE_WRITE => workspace::run_write(args).await,
        TOOL_WORKSPACE_EDIT => workspace::run_edit(args).await,
        TOOL_RESULT_READ => super::results::run_read(args, context.result_page_bytes),
        TOOL_SCREEN_READ => screen::run(core, args, context.vision).await,
        TOOL_SCREEN_PLAN => screen::run_plan(core, args).await,
        TOOL_MEMORY_SEARCH => memory::run_search(context, args).await,
        TOOL_MEMORY_WRITE => memory::run_write(context, args).await,
        TOOL_MEMORY_FORGET => memory::run_forget(context, args).await,
        // 兼容旧提示词里的 `knowledge_search` 调用：独立 `ai::kb` 已下线，
        // 参数键映射后统一转发到 `memory_search`，避免老会话调用报错。
        TOOL_KNOWLEDGE_SEARCH => {
            let mapped = alias_knowledge_args(args);
            memory::run_search(context, &mapped).await
        }
        TOOL_REMOTE_LIST => remote::run_list(core).await,
        TOOL_REMOTE_SSH_EXEC => remote::run_ssh_exec(core, args, context.result_page_bytes).await,
        TOOL_REMOTE_SESSION_LIST => remote::run_session_list(core).await,
        TOOL_REMOTE_TARGET_UPSERT => remote::run_target_upsert(core, args).await,
        TOOL_REMOTE_TARGET_DELETE => remote::run_target_delete(core, args).await,
        TOOL_REMOTE_SSH_OPEN => remote::run_ssh_open(core, args).await,
        TOOL_REMOTE_SSH_READ => remote::run_ssh_read(core, args, context.result_page_bytes).await,
        TOOL_REMOTE_SSH_WRITE => remote::run_ssh_write(core, args).await,
        TOOL_REMOTE_SSH_RESIZE => remote::run_ssh_resize(core, args).await,
        TOOL_REMOTE_SSH_CLOSE => remote::run_ssh_close(core, args).await,
        TOOL_REMOTE_SESSION_CLOSE => remote::run_session_close(core, args).await,
        TOOL_REMOTE_RDP_OPEN => remote_rdp::run_open(core, args).await,
        TOOL_REMOTE_RDP_FRAME => remote_rdp::run_frame(core, args, context.vision).await,
        TOOL_REMOTE_RDP_INPUT => remote_rdp::run_input(core, args).await,
        TOOL_REMOTE_SFTP_LIST => remote_sftp::run_list(core, args, context.result_page_bytes).await,
        TOOL_REMOTE_SFTP_READ => remote_sftp::run_read(core, args, context.result_page_bytes).await,
        TOOL_REMOTE_SFTP_WRITE => remote_sftp::run_write(core, args).await,
        TOOL_REMOTE_SFTP_MKDIR => remote_sftp::run_mkdir(core, args).await,
        TOOL_REMOTE_SFTP_REMOVE => remote_sftp::run_remove(core, args).await,
        TOOL_REMOTE_SFTP_RENAME => remote_sftp::run_rename(core, args).await,
        TOOL_MCP_LIST_SERVERS => run_mcp_list_servers(context).await,
        TOOL_MCP_ADD_SERVER => run_mcp_add_server(context, args).await,
        TOOL_MCP_REMOVE_SERVER => run_mcp_remove_server(context, args).await,
        TOOL_MCP_REFRESH => run_mcp_refresh(context, args).await,
        TOOL_SKILL_LIST => skill::run_list(core).await,
        TOOL_SKILL_READ => skill::run_read(core, args).await,
        TOOL_SKILL_WRITE => skill::run_write(core, args).await,
        TOOL_SKILL_DELETE => skill::run_delete(core, args).await,
        _ if name.starts_with(MCP_TOOL_PREFIX) => run_mcp(context, name, args).await,
        other => Err(ToolError::invalid(format!("未知工具 `{other}`"))),
    }
}

/// 执行一个外部 MCP 工具。
///
/// 脱敏只作用于日志与回执：真实参数原样发给 MCP server，否则带凭据的工具
/// 根本无法工作；但日志与模型看到的结果里不能出现明文凭据。
async fn run_mcp(
    context: &ToolContext<'_>,
    name: &str,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let Some(hub) = context.mcp.clone() else {
        return Err(ToolError::new(
            "MCP_UNAVAILABLE",
            format!("本次 run 没有接入 MCP 客户端，无法调用 `{name}`"),
        ));
    };
    tracing::debug!(
        tool = name,
        args = %crate::redact::redact(&args.to_string()),
        "调用 MCP 工具"
    );
    let outcome = hub.call_tool(name, args).await?;
    Ok(redact_outcome(outcome))
}

/// 取本次 run 的 MCP 中枢。
///
/// 优先用 `ToolContext` 显式注入的实例；没注入时退回进程级共享实例。
/// 生产路径两者指向同一份连接与工具缓存，退回分支让手工调试和单测
/// 不必每次手动注入，也避免 AI 因为上下文少一个字段就失去 MCP 管理能力。
fn mcp_hub(context: &ToolContext<'_>) -> Result<Arc<McpHub>, ToolError> {
    context
        .mcp
        .clone()
        .or_else(McpHub::current)
        .ok_or_else(|| ToolError::new(MCP_UNAVAILABLE_CODE, "本次 run 没有接入 MCP 客户端"))
}

/// 把 `McpHub` 的 `CODE: 中文原因` 错误串拆成结构化工具错误。
///
/// 拆不出稳定错误码时（例如配置解析失败只给了中文句子）整串落到
/// `MCP_ERROR`，保证模型永远能拿到一个可判断的错误码。
fn mcp_tool_error(raw: String) -> ToolError {
    match raw.split_once(':') {
        Some((code, message)) if !code.is_empty() && !code.contains(char::is_whitespace) => {
            ToolError::new(code.trim().to_owned(), message.trim().to_owned())
        }
        _ => ToolError::new(MCP_ERROR_CODE, raw),
    }
}

/// 统一把服务器展示态数组装成工具回执。
fn mcp_views_outcome(views: Vec<crate::mcp::McpServerView>) -> Result<ToolOutcome, ToolError> {
    let value = serde_json::to_value(views)
        .map_err(|err| ToolError::new(MCP_SERIALIZE_FAILED, err.to_string()))?;
    Ok(ToolOutcome::text(value))
}

/// `mcp_list_servers`：只读配置与内存快照，不触发连接。
async fn run_mcp_list_servers(context: &ToolContext<'_>) -> Result<ToolOutcome, ToolError> {
    let hub = mcp_hub(context)?;
    let views = hub.list_servers().await.map_err(mcp_tool_error)?;
    mcp_views_outcome(views)
}

/// `mcp_add_server`：保存配置后立刻连接；连接失败只写在单台的 lastError 上。
async fn run_mcp_add_server(
    context: &ToolContext<'_>,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let config = args
        .get(ARG_MCP_CONFIG)
        .ok_or_else(|| ToolError::invalid("缺少 config 参数（MCP 服务器配置对象）"))?;
    let hub = mcp_hub(context)?;
    let views = hub.add_server(config).await.map_err(mcp_tool_error)?;
    mcp_views_outcome(views)
}

/// `mcp_remove_server`：按名字移除并断开；名字不存在由 McpHub 报 NOT_FOUND。
async fn run_mcp_remove_server(
    context: &ToolContext<'_>,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let name = args
        .get(ARG_MCP_NAME)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| ToolError::invalid("缺少 name 参数（MCP 服务器名）"))?;
    let hub = mcp_hub(context)?;
    let views = hub.remove_server(name).await.map_err(mcp_tool_error)?;
    mcp_views_outcome(views)
}

/// `mcp_refresh`：name 可选；省略时刷新全部服务器。
async fn run_mcp_refresh(
    context: &ToolContext<'_>,
    args: &Value,
) -> Result<ToolOutcome, ToolError> {
    let name = args
        .get(ARG_MCP_NAME)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let hub = mcp_hub(context)?;
    let views = hub.refresh(name).await.map_err(mcp_tool_error)?;
    mcp_views_outcome(views)
}

/// 对工具回执做脱敏：文本块逐条 `redact`，结构化结果递归处理字符串值。
///
/// 两处都要盖：文本块会进模型上下文，`structured` 会进审计与 run 汇总，
/// 只盖一处等于没盖。
fn redact_outcome(mut outcome: ToolOutcome) -> ToolOutcome {
    for item in &mut outcome.content {
        if let super::types::ToolContent::Text(text) = item {
            *text = crate::redact::redact(text);
        }
    }
    outcome.structured = redact_value(&outcome.structured);
    outcome
}

/// 递归脱敏 JSON 里的字符串值；键名与结构保持不变。
fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::redact::redact(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(key, item)| (key.clone(), redact_value(item))).collect())
        }
        other => other.clone(),
    }
}

/// 把旧版 `knowledge_search` 的参数映射成记忆检索的参数键。
///
/// 旧提示词可能仍按知识库的键名调用（`q` / `k` / `namespaces` 等）。别名层
/// 只保留记忆检索认识的键；`namespaces` / `max_tokens` / `filters` 在记忆
/// 检索里没有对应语义，直接丢弃而不是报错，否则老调用会整条失败。
fn alias_knowledge_args(args: &Value) -> Value {
    let mut mapped = serde_json::Map::new();
    // 关键词：新键 `query` 优先，其次旧知识库的 `q`。
    if let Some(value) = args.get("query").or_else(|| args.get("q")) {
        mapped.insert("query".to_owned(), value.clone());
    }
    // 条数：新键 `limit` 优先，其次旧知识库的 `k`。
    if let Some(value) = args.get("limit").or_else(|| args.get("k")) {
        mapped.insert("limit".to_owned(), value.clone());
    }
    // 作用域相关键原样透传，调用方显式指定时不要覆盖。
    for key in ["scope", "scope_key", "history_of"] {
        if let Some(value) = args.get(key) {
            mapped.insert(key.to_owned(), value.clone());
        }
    }
    // 旧知识表是全局可查的，迁移后落在 global 作用域。别名调用没有显式
    // 作用域时也落到 global，否则老调用只会查到本次 run 的空结果。
    if !mapped.contains_key("scope") && !mapped.contains_key("scope_key") {
        mapped.insert("scope".to_owned(), json!("global"));
    }
    Value::Object(mapped)
}

/// 占用一次 `screen_read` 配额；超出上限时回退计数并报错。
fn take_screen_budget(context: &ToolContext<'_>) -> Result<(), ToolError> {
    use std::sync::atomic::Ordering;
    let used = context.screen_reads.fetch_add(1, Ordering::Relaxed);
    if used >= MAX_SCREEN_READ_PER_RUN {
        // 超限后回退计数，避免后续统计虚高。
        context.screen_reads.fetch_sub(1, Ordering::Relaxed);
        return Err(ToolError::new(
            "SCREEN_READ_BUDGET_EXCEEDED",
            format!(
                "本 run 的视觉输入（`{TOOL_SCREEN_READ}` / `{TOOL_REMOTE_RDP_FRAME}`）已达上限 {MAX_SCREEN_READ_PER_RUN} 次；读屏是低频动作，请改用 `{TOOL_AGENT_EXEC}` 取 stdout 或 `screenshot` 命令"
            ),
        ));
    }
    Ok(())
}

/// 工具参数读取器。
///
/// 只做「类型 + 必填 + 范围」三件事；业务语义留给各工具自己校验。
pub(crate) struct Args<'a> {
    /// 原始 JSON 参数对象。
    value: &'a Value,
}

impl<'a> Args<'a> {
    /// 包装一份原始参数。
    pub(crate) fn new(value: &'a Value) -> Self {
        Self { value }
    }

    /// 必填字符串；自动去掉首尾空白并拒绝空串。
    pub(crate) fn required_str(&self, key: &str) -> Result<&'a str, ToolError> {
        self.optional_str(key)?.ok_or_else(|| ToolError::invalid(format!("缺少必填参数 `{key}`")))
    }

    /// 必填字符串，保留原始内容（不 trim、允许空串），用于文件正文与替换片段。
    pub(crate) fn required_raw_str(&self, key: &str) -> Result<&'a str, ToolError> {
        match self.value.get(key) {
            Some(Value::String(text)) => Ok(text),
            None | Some(Value::Null) => Err(ToolError::invalid(format!("缺少必填参数 `{key}`"))),
            Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是字符串"))),
        }
    }

    /// 可选字符串；空串按未提供处理。
    pub(crate) fn optional_str(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => {
                let trimmed = text.trim();
                if trimmed.is_empty() { Ok(None) } else { Ok(Some(trimmed)) }
            }
            Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是字符串"))),
        }
    }

    /// 可选布尔。
    pub(crate) fn optional_bool(&self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(ToolError::invalid(format!("参数 `{key}` 必须是布尔值"))),
        }
    }

    /// 可选整数，带上下界。
    pub(crate) fn optional_u64(
        &self,
        key: &str,
        minimum: u64,
        maximum: u64,
    ) -> Result<Option<u64>, ToolError> {
        match self.value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => {
                let number = value
                    .as_u64()
                    .ok_or_else(|| ToolError::invalid(format!("参数 `{key}` 必须是非负整数")))?;
                if number < minimum || number > maximum {
                    return Err(ToolError::invalid(format!(
                        "参数 `{key}` 必须在 {minimum}..{maximum} 之间，收到 {number}"
                    )));
                }
                Ok(Some(number))
            }
        }
    }

    /// 可选浮点数，带上下界。
    ///
    /// 拒绝 NaN / ±Inf：这类值会让后续尺寸、缩放计算失真，必须在入口挡掉。
    pub(crate) fn optional_f64(
        &self,
        key: &str,
        minimum: f64,
        maximum: f64,
    ) -> Result<Option<f64>, ToolError> {
        match self.value.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => {
                let number = value
                    .as_f64()
                    .ok_or_else(|| ToolError::invalid(format!("参数 `{key}` 必须是数字")))?;
                if !number.is_finite() {
                    return Err(ToolError::invalid(format!("参数 `{key}` 必须是有限数字")));
                }
                if number < minimum || number > maximum {
                    return Err(ToolError::invalid(format!(
                        "参数 `{key}` 必须在 {minimum}..{maximum} 之间，收到 {number}"
                    )));
                }
                Ok(Some(number))
            }
        }
    }

    /// 读取 agent ID 并归一化成 8 位大写十六进制。
    ///
    /// `agent_list` 返回的 `AgentID` 是十进制数字；`/agents/{id}` 只接受
    /// 十六进制字符串。这里统一转换，避免调用方自己做进制猜测。
    pub(crate) fn agent_id(&self) -> Result<String, ToolError> {
        let value =
            self.value.get("agent").ok_or_else(|| ToolError::invalid("缺少必填参数 `agent`"))?;
        coerce_agent_id(value)
    }
}

/// 把 JSON 值形式的 agent ID 归一化成 8 位大写十六进制。
///
/// 数字按十进制解释；字符串纯数字按十进制，带 `0x` 前缀或含 a-f 的按十六进制。
/// `agent_list` 返回的 `AgentID` 就是十进制数字，原样回传即可。
pub(crate) fn coerce_agent_id(value: &Value) -> Result<String, ToolError> {
    match value {
        Value::Number(number) => {
            let raw =
                number.as_u64().ok_or_else(|| ToolError::invalid("agent ID 必须是非负整数"))?;
            let id = u32::try_from(raw)
                .map_err(|_| ToolError::invalid(format!("agent ID 超出 u32 范围：{raw}")))?;
            Ok(format!("{id:08X}"))
        }
        Value::String(text) => normalize_agent_id(text),
        _ => Err(ToolError::invalid("agent ID 必须是十六进制字符串或十进制整数")),
    }
}

/// 把字符串形式的 agent ID 归一化成 8 位大写十六进制。
///
/// 纯数字按十进制处理（与 [`coerce_agent_id`] 一致）；含 a-f 或加 `0x` 前缀
/// 时按十六进制处理。8 位纯数字若要按十六进制解释，必须显式写 `0x` 前缀。
pub(crate) fn normalize_agent_id(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    let has_hex_prefix = trimmed.starts_with("0x") || trimmed.starts_with("0X");
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);

    // 纯十进制：`agent_list` 的 AgentID 就是这种形状，直接按 u32 解析。
    if !has_hex_prefix && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        let value: u32 = digits
            .parse()
            .map_err(|_| ToolError::invalid(format!("agent ID 十进制无法解析：{raw:?}")))?;
        return Ok(format!("{value:08X}"));
    }

    if digits.is_empty() || digits.len() > 8 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ToolError::invalid(format!(
            "agent ID 必须是 1-8 位十六进制或十进制 u32，收到 {raw:?}"
        )));
    }
    let value = u32::from_str_radix(digits, 16)
        .map_err(|_| ToolError::invalid(format!("agent ID 无法解析：{raw:?}")))?;
    Ok(format!("{value:08X}"))
}

#[cfg(test)]
mod tests;
