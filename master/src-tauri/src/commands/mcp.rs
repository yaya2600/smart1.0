//! MCP 客户端管理命令。
//!
//! 契约：`master/src/lib/mcpApi.ts`。
//!
//! 四条命令都直调进程内共享的 `McpHub`：配置读写、连接建立、工具发现与
//! 崩溃隔离全在 core 层，命令层只做参数透传与 JSON 序列化，不复制业务逻辑。
//! 返回值统一是裸数组，对应 `McpServerView[]`；错误保持 `CODE: 中文原因`
//! 的裸字符串，前端按首个冒号分支。

use std::sync::Arc;

use smartlink_app::Core;
use smartlink_core::ai::{McpHub, McpServerView};
use tauri::State;

/// 取进程内共享的 MCP 中枢；首次调用时用当前连接池初始化。
///
/// 单进程单用户下全局只有这一份实例，四个命令与 AI 工具层看到的是同一批
/// 连接与工具缓存。
fn hub(state: &State<'_, Arc<Core>>) -> Arc<McpHub> {
    McpHub::global(state.db.pool().clone())
}

/// 把展示态数组转成前端要的 JSON；序列化失败只可能是字段类型异常。
fn to_json(views: Vec<McpServerView>) -> Result<serde_json::Value, String> {
    serde_json::to_value(views).map_err(|err| format!("SERIALIZE_FAILED: {err}"))
}

/// 列出全部 MCP 服务器与连接状态。
#[tauri::command]
pub async fn mcp_list_servers(state: State<'_, Arc<Core>>) -> Result<serde_json::Value, String> {
    let views = hub(&state).list_servers().await?;
    to_json(views)
}

/// 新增或同名更新一个 MCP 服务器。
#[tauri::command]
pub async fn mcp_add_server(
    state: State<'_, Arc<Core>>,
    config: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let views = hub(&state).add_server(&config).await?;
    to_json(views)
}

/// 移除一个 MCP 服务器。
#[tauri::command]
pub async fn mcp_remove_server(
    state: State<'_, Arc<Core>>,
    name: String,
) -> Result<serde_json::Value, String> {
    let views = hub(&state).remove_server(&name).await?;
    to_json(views)
}

/// 重连并刷新工具清单；`name` 省略时刷新全部。
#[tauri::command]
pub async fn mcp_refresh(
    state: State<'_, Arc<Core>>,
    name: Option<String>,
) -> Result<serde_json::Value, String> {
    let views = hub(&state).refresh(name).await?;
    to_json(views)
}
