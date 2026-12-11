//! AI 工具按当前会话协议（Agent / SSH / RDP）自动裁剪逻辑（WP-2.3）。
//!
//! 从 `tools/mod.rs` 拆出，独立维护域关键词与可见性规则。

use super::*;

/// 本次 AI run 暴露给模型的工具裁剪域（WP-2.3）。
///
/// 目的：当用户明确聚焦在单一会话类型且指令未提及其他域时，从发给模型的
/// 工具定义里裁掉无关协议的工具，缩短系统上下文并减少模型误选工具；
/// 服务端执行层 [`call`] 仍接收全量工具名作为兜底。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolScope {
    /// 全量工具面（无焦点、多协议焦点、或用户指令明确跨协议时使用）。
    #[default]
    Full,
    /// 聚焦 Agent 会话：保留 Agent / 监听器 / 通用 / 本机工作区 / 记忆 / Skill / MCP 工具。
    Agent,
    /// 聚焦 SSH 会话：保留 SSH / SFTP / 远程目标管理 / 通用 / 本机工作区 / 记忆 / Skill / MCP 工具。
    Ssh,
    /// 聚焦 RDP 图形桌面：保留 RDP / 远程目标管理 / 通用 / 本机工作区 / 记忆 / Skill / MCP 工具。
    Rdp,
}

impl ToolScope {
    /// 用于日志展示的稳定短名。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Agent => "agent",
            Self::Ssh => "ssh",
            Self::Rdp => "rdp",
        }
    }
}

/// 仅属于 Agent 域的工具名清单。
const AGENT_ONLY_TOOLS: &[&str] = &[
    TOOL_AGENT_EXEC,
    TOOL_FILE_TRANSFER,
    TOOL_AGENT_KILL,
    TOOL_LISTENER_CONTROL,
    TOOL_SMARTLINK_API,
    TOOL_SCREEN_READ,
    TOOL_SCREEN_PLAN,
];

/// 仅属于 SSH / SFTP 域的工具名清单。
const SSH_ONLY_TOOLS: &[&str] = &[
    TOOL_REMOTE_SSH_EXEC,
    TOOL_REMOTE_SSH_OPEN,
    TOOL_REMOTE_SSH_READ,
    TOOL_REMOTE_SSH_WRITE,
    TOOL_REMOTE_SSH_RESIZE,
    TOOL_REMOTE_SSH_CLOSE,
    TOOL_REMOTE_SFTP_LIST,
    TOOL_REMOTE_SFTP_READ,
    TOOL_REMOTE_SFTP_WRITE,
    TOOL_REMOTE_SFTP_MKDIR,
    TOOL_REMOTE_SFTP_REMOVE,
    TOOL_REMOTE_SFTP_RENAME,
];

/// 仅属于 RDP 域的工具名清单。
const RDP_ONLY_TOOLS: &[&str] =
    &[TOOL_REMOTE_RDP_OPEN, TOOL_REMOTE_RDP_FRAME, TOOL_REMOTE_RDP_INPUT];

/// SSH 与 RDP 共用的远程目标/会话管理工具名清单（Agent 域裁掉以减少噪音）。
const REMOTE_MGMT_TOOLS: &[&str] = &[
    TOOL_REMOTE_LIST,
    TOOL_REMOTE_SESSION_LIST,
    TOOL_REMOTE_TARGET_UPSERT,
    TOOL_REMOTE_TARGET_DELETE,
    TOOL_REMOTE_SESSION_CLOSE,
];

/// 指令里提及 Agent 域的关键词（命中时若当前非 Agent 域则放宽到 `Full`）。
const AGENT_MENTION_KEYWORDS: &[&str] = &[
    "agent",
    "beacon",
    "demon",
    "archon",
    "phantom",
    "specter",
    "listener",
    "payload",
    "loot",
    "bof",
    "监听器",
    "载荷",
    "上线",
    "马子",
];

/// 指令里提及 SSH / SFTP 域的关键词。
const SSH_MENTION_KEYWORDS: &[&str] = &["ssh", "sftp", "pty"];

/// 指令里提及 RDP 图形桌面域的关键词。
const RDP_MENTION_KEYWORDS: &[&str] = &["rdp", "远程桌面", "mstsc"];

/// 判断用户指令（已小写）是否显式提到了某个域关键词；英文词要求非字母数字边界避免子串误伤。
fn mentions_any(lower_instruction: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| {
        if kw.is_ascii() {
            contains_ascii_token(lower_instruction, kw)
        } else {
            lower_instruction.contains(kw)
        }
    })
}

/// ASCII 词边界匹配：防止例如 `"ssha"` / `"agentic"` 之类误触跨协议放宽。
fn contains_ascii_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_idx = abs + nlen;
        let right_ok = right_idx == bytes.len() || !bytes[right_idx].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + nlen;
    }
    false
}

/// 根据当前附着上下文的协议列表与本轮用户指令推导工具裁剪域。
///
/// 规则：
/// 1. 没有任何已知协议或同时附着多种不同协议 → [`ToolScope::Full`]；
/// 2. 所有附着对象都属于同一协议（`agent` / `ssh` / `rdp`），先锁定该域；
/// 3. 若用户指令中显式提到其他协议关键词（例如聚焦 SSH 时要求「帮我开一下 RDP」），
///    自动放宽回 [`ToolScope::Full`]，避免把用户需要的工具裁掉。
#[must_use]
pub fn infer_tool_scope(attached_protocols: &[&str], instruction: &str) -> ToolScope {
    let mut candidate: Option<ToolScope> = None;
    for raw in attached_protocols {
        let parsed = match raw.trim().to_ascii_lowercase().as_str() {
            "agent" | "session" => Some(ToolScope::Agent),
            "ssh" | "sftp" => Some(ToolScope::Ssh),
            "rdp" => Some(ToolScope::Rdp),
            _ => None,
        };
        let Some(scope) = parsed else {
            return ToolScope::Full;
        };
        match candidate {
            None => candidate = Some(scope),
            Some(prev) if prev == scope => {}
            Some(_) => return ToolScope::Full,
        }
    }

    let Some(scope) = candidate else {
        return ToolScope::Full;
    };

    let lower = instruction.to_ascii_lowercase();
    let cross_domain = match scope {
        ToolScope::Agent => {
            mentions_any(&lower, SSH_MENTION_KEYWORDS) || mentions_any(&lower, RDP_MENTION_KEYWORDS)
        }
        ToolScope::Ssh => {
            mentions_any(&lower, AGENT_MENTION_KEYWORDS)
                || mentions_any(&lower, RDP_MENTION_KEYWORDS)
        }
        ToolScope::Rdp => {
            mentions_any(&lower, AGENT_MENTION_KEYWORDS)
                || mentions_any(&lower, SSH_MENTION_KEYWORDS)
        }
        ToolScope::Full => false,
    };

    if cross_domain { ToolScope::Full } else { scope }
}

/// 判断某个工具名是否在指定 [`ToolScope`] 中可见。
fn tool_visible_in_scope(name: &str, scope: ToolScope) -> bool {
    match scope {
        ToolScope::Full => true,
        ToolScope::Agent => {
            !SSH_ONLY_TOOLS.contains(&name)
                && !RDP_ONLY_TOOLS.contains(&name)
                && !REMOTE_MGMT_TOOLS.contains(&name)
        }
        ToolScope::Ssh => !AGENT_ONLY_TOOLS.contains(&name) && !RDP_ONLY_TOOLS.contains(&name),
        ToolScope::Rdp => !AGENT_ONLY_TOOLS.contains(&name) && !SSH_ONLY_TOOLS.contains(&name),
    }
}

/// 按 [`ToolScope`] 裁剪后的工具定义清单；外部 `mcp__*` 工具与通用工具始终保留。
#[must_use]
pub fn definitions_for_scope(scope: ToolScope) -> Vec<ToolDefinition> {
    let all = definitions();
    if scope == ToolScope::Full {
        return all;
    }
    all.into_iter().filter(|tool| tool_visible_in_scope(&tool.name, scope)).collect()
}
