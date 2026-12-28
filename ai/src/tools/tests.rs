//! i::tools 顶层工具定义、域裁剪与参数归一化单测。

use super::runtime::{CoreCommand, DispatchFuture};
use super::*;

/// 十进制数字、十进制字符串、0x 前缀和十六进制字符串都落到 8 位大写十六进制。
#[test]
fn agent_id_accepts_decimal_and_hex() {
    assert_eq!(coerce_agent_id(&json!(114135542)).expect("数字"), "06CD91F6");
    assert_eq!(coerce_agent_id(&json!("114135542")).expect("十进制字符串"), "06CD91F6");
    assert_eq!(coerce_agent_id(&json!("3381883385")).expect("十进制字符串"), "C99371F9");
    assert_eq!(coerce_agent_id(&json!("0x1a")).expect("0x 前缀"), "0000001A");
    assert_eq!(coerce_agent_id(&json!("06CD91F6")).expect("十六进制字符串"), "06CD91F6");
    assert_eq!(coerce_agent_id(&json!(1)).expect("小数字"), "00000001");
}

/// 负数、非法字符、超出 u32 的十进制、空值都必须拒绝。
#[test]
fn agent_id_rejects_invalid_values() {
    assert!(coerce_agent_id(&json!(-1)).is_err());
    assert!(coerce_agent_id(&json!("not-hex")).is_err());
    assert!(coerce_agent_id(&json!("9999999999")).is_err());
    assert!(coerce_agent_id(&json!("")).is_err());
    assert!(coerce_agent_id(&json!(null)).is_err());
}

/// `Args::agent_id` 走同一套归一化，避免工具之间规则不一致。
#[test]
fn args_agent_id_uses_shared_rule() {
    let value = json!({ "agent": "114135542" });
    let args = Args::new(&value);
    assert_eq!(args.agent_id().expect("十进制字符串"), "06CD91F6");
}

/// 第 21 次读屏必须被预算拦下，且超限不会把计数继续抬高。
#[test]
fn screen_budget_rejects_after_limit() {
    let context = ToolContext::new("tester", 4096);
    for _ in 0..MAX_SCREEN_READ_PER_RUN {
        take_screen_budget(&context).expect("上限内应放行");
    }
    let error = take_screen_budget(&context).expect_err("第 21 次应被拒绝");
    assert_eq!(error.code, "SCREEN_READ_BUDGET_EXCEEDED");
    // 超限分支回退了计数，所以仍停在上限值，而不是 21。
    assert_eq!(
        context.screen_reads.load(std::sync::atomic::Ordering::Relaxed),
        MAX_SCREEN_READ_PER_RUN
    );
}

/// 默认上下文保留视觉能力（单测直调），可用构造器显式关闭。
#[test]
fn tool_context_vision_defaults_on_and_can_be_disabled() {
    let enabled = ToolContext::new("tester", 4096);
    assert!(enabled.vision, "默认应保留图片链路");
    let disabled = ToolContext::new("tester", 4096).with_vision(false);
    assert!(!disabled.vision, "with_vision(false) 应关闭图片链路");
}

/// 四个 MCP 管理工具必须出现在工具面里，名字与 Tauri 命令层逐字一致。
#[test]
fn definitions_include_mcp_management_tools() {
    let names: std::collections::HashSet<String> =
        definitions().into_iter().map(|tool| tool.name).collect();
    for name in
        [TOOL_MCP_LIST_SERVERS, TOOL_MCP_ADD_SERVER, TOOL_MCP_REMOVE_SERVER, TOOL_MCP_REFRESH]
    {
        assert!(names.contains(name), "工具面缺少 `{name}`");
    }
}

/// 四个 skill 管理工具必须出现在工具面里，且描述非空。
#[test]
fn definitions_include_skill_tools() {
    let tools = definitions();
    let names: std::collections::HashSet<String> =
        tools.iter().map(|tool| tool.name.clone()).collect();
    for name in [TOOL_SKILL_LIST, TOOL_SKILL_READ, TOOL_SKILL_WRITE, TOOL_SKILL_DELETE] {
        assert!(names.contains(name), "工具面缺少 `{name}`");
        let tool = tools.iter().find(|tool| tool.name == name).expect("刚断言过存在");
        assert!(!tool.description.is_empty(), "`{name}` 的 description 不能为空");
    }
}

/// 六个 SFTP 文件工具必须出现在工具面里，且描述非空。
#[test]
fn definitions_include_sftp_tools() {
    let tools = definitions();
    let names: std::collections::HashSet<String> =
        tools.iter().map(|tool| tool.name.clone()).collect();
    for name in [
        TOOL_REMOTE_SFTP_LIST,
        TOOL_REMOTE_SFTP_READ,
        TOOL_REMOTE_SFTP_WRITE,
        TOOL_REMOTE_SFTP_MKDIR,
        TOOL_REMOTE_SFTP_REMOVE,
        TOOL_REMOTE_SFTP_RENAME,
    ] {
        assert!(names.contains(name), "工具面缺少 `{name}`");
        let tool = tools.iter().find(|tool| tool.name == name).expect("刚断言过存在");
        assert!(!tool.description.is_empty(), "`{name}` 的 description 不能为空");
    }
}

/// MCP 管理工具只走 `McpHub`，不应向核心派发命令；这里用空实现兜底。
struct NoopCore;

impl CoreDispatch for NoopCore {
    fn dispatch<'a>(
        &'a self,
        _command: CoreCommand,
    ) -> DispatchFuture<'a, Result<Value, ToolError>> {
        Box::pin(async {
            Err(ToolError::api("UNEXPECTED_DISPATCH", "MCP 管理工具不走核心命令"))
        })
    }

    fn read_loot<'a>(&'a self, _loot_id: i64) -> DispatchFuture<'a, Result<Vec<u8>, ToolError>> {
        Box::pin(async { Err(ToolError::not_found("测试里没有 loot")) })
    }
}

/// 空配置下 `mcp_list_servers` 返回空数组，不报错也不 panic。
#[tokio::test]
async fn mcp_list_servers_empty_config_returns_empty_array() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("内存库应能打开");
    sqlx::query(include_str!("../../../database/migrations/20261119000000_ts_settings.sql"))
        .execute(&pool)
        .await
        .expect("ts_settings 应能建表");
    let context = ToolContext::new("tester", 4096).with_mcp(Some(Arc::new(McpHub::new(pool))));
    let outcome =
        call(&NoopCore, &context, TOOL_MCP_LIST_SERVERS, &json!({})).await.expect("空配置应成功");
    assert_eq!(outcome.structured, json!([]), "空配置应返回空数组");
}

/// WP-2.3：无焦点与多协议混合焦点均回落 Full；单一协议聚焦且指令未跨协议时锁定对应域。
#[test]
fn infer_tool_scope_tracks_focus_and_cross_domain_mentions() {
    assert_eq!(infer_tool_scope(&[], "帮我看看系统版本"), ToolScope::Full);
    assert_eq!(infer_tool_scope(&["agent"], "查看进程列表"), ToolScope::Agent);
    assert_eq!(infer_tool_scope(&["ssh"], "查看磁盘空间"), ToolScope::Ssh);
    assert_eq!(infer_tool_scope(&["rdp"], "点一下开始菜单"), ToolScope::Rdp);
    // 同时附着不同协议，放宽为全量。
    assert_eq!(infer_tool_scope(&["agent", "ssh"], "对比两台机器"), ToolScope::Full);
    // 聚焦 SSH 但指令明确提到 RDP 或 Agent 时放宽为全量。
    assert_eq!(infer_tool_scope(&["ssh"], "顺便连一下远程桌面看看"), ToolScope::Full);
    assert_eq!(infer_tool_scope(&["ssh"], "用 agent 下发命令"), ToolScope::Full);
    assert_eq!(infer_tool_scope(&["agent"], "打开 SSH 看看日志"), ToolScope::Full);
    assert_eq!(infer_tool_scope(&["rdp"], "通过 sftp 拉个文件"), ToolScope::Full);
    // 英文词边界：非独立单词不误触放宽。
    assert_eq!(infer_tool_scope(&["ssh"], "检查 agentic 脚本"), ToolScope::Ssh);
}

/// WP-2.3：按域裁剪后的工具定义剔除无关协议工具，且始终保留通用 / 工作区 / 记忆 / Skill / MCP 工具。
#[test]
fn definitions_for_scope_prunes_unrelated_protocol_tools() {
    let full_count = definitions_for_scope(ToolScope::Full).len();

    let agent_names: std::collections::HashSet<String> =
        definitions_for_scope(ToolScope::Agent).into_iter().map(|t| t.name).collect();
    assert!(agent_names.len() < full_count, "Agent 域工具数应明显少于全量");
    assert!(agent_names.contains(TOOL_AGENT_EXEC));
    assert!(agent_names.contains(TOOL_SCREEN_READ));
    assert!(agent_names.contains(TOOL_WORKSPACE_READ));
    assert!(!agent_names.contains(TOOL_REMOTE_SSH_OPEN));
    assert!(!agent_names.contains(TOOL_REMOTE_SFTP_LIST));
    assert!(!agent_names.contains(TOOL_REMOTE_RDP_FRAME));

    let ssh_names: std::collections::HashSet<String> =
        definitions_for_scope(ToolScope::Ssh).into_iter().map(|t| t.name).collect();
    assert!(ssh_names.len() < full_count, "SSH 域工具数应少于全量");
    assert!(ssh_names.contains(TOOL_REMOTE_SSH_OPEN));
    assert!(ssh_names.contains(TOOL_REMOTE_SFTP_LIST));
    assert!(ssh_names.contains(TOOL_REMOTE_SESSION_CLOSE));
    assert!(!ssh_names.contains(TOOL_AGENT_EXEC));
    assert!(!ssh_names.contains(TOOL_REMOTE_RDP_FRAME));

    let rdp_names: std::collections::HashSet<String> =
        definitions_for_scope(ToolScope::Rdp).into_iter().map(|t| t.name).collect();
    assert!(rdp_names.len() < full_count, "RDP 域工具数应少于全量");
    assert!(rdp_names.contains(TOOL_REMOTE_RDP_FRAME));
    assert!(rdp_names.contains(TOOL_REMOTE_RDP_INPUT));
    assert!(rdp_names.contains(TOOL_REMOTE_SESSION_CLOSE));
    assert!(!rdp_names.contains(TOOL_AGENT_EXEC));
    assert!(!rdp_names.contains(TOOL_REMOTE_SSH_OPEN));
    assert!(!rdp_names.contains(TOOL_REMOTE_SFTP_LIST));
}

/// 废弃重复工具 `knowledge_search` 不再暴露给模型，但执行层仍保留兼容转发至 `memory_search`。
#[tokio::test]
async fn knowledge_search_hidden_from_definitions_but_still_aliased_on_call() {
    let names: std::collections::HashSet<String> =
        definitions().into_iter().map(|tool| tool.name).collect();
    assert!(names.contains(TOOL_MEMORY_SEARCH));
    assert!(
        !names.contains(TOOL_KNOWLEDGE_SEARCH),
        "已下线的重复工具 knowledge_search 不应再出现在工具清单里"
    );

    // 未绑定记忆库时调用别名应转发到 memory_search 返回 MEMORY_UNAVAILABLE，而非「未知工具」。
    let context = ToolContext::new("tester", 4096);
    let err = call(&NoopCore, &context, TOOL_KNOWLEDGE_SEARCH, &json!({ "query": "test" }))
        .await
        .expect_err("未绑定记忆库应返回 MEMORY_UNAVAILABLE");
    assert_eq!(err.code, "MEMORY_UNAVAILABLE");
}
