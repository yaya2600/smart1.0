//! 长期记忆命令：列表 / 历史链 / 写入 / 软删四条路径直调 `AiRuntime`。
//!
//! 前端契约见 `master/src/lib/memoryApi.ts`（参数 camelCase，`entry` 的
//! `source_run_id` 保持 snake_case，因为 `NewMemory` 不做字段重命名）。
//! 本层只做参数归一与错误映射；作用域解析、同标题覆盖、敏感形态拦截、
//! 过期与容量归档全部由 `smartlink_core::ai::memory` 负责，这里不复制规则。
//!
//! 单用户模型：`operator` 缺省固定为 `local`，前端即使不传也不会落空。

use std::sync::Arc;

use smartlink_app::Core;
use smartlink_core::ai::memory::{MemoryScope, MemorySource, MemoryTrust};
use smartlink_core::ai::{MemoryEntry, NewMemory};
use tauri::State;

use super::ai::{SINGLE_OPERATOR, ai_command_error};

/// 列表默认条数；与 `memoryApi.ts` 的 `MAX_MEMORY_LIST_LIMIT` 对齐。
///
/// 核心层会把值夹在 1..=[`smartlink_core::ai::memory` 的上限]，命令层不重复钳制。
const DEFAULT_LIST_LIMIT: usize = 200;

/// 参数错误码前缀；前端按 `CODE: 正文` 解析。
const ERROR_INVALID_ARGS: &str = "INVALID_ARGS";

/// 列出一个作用域下的当前有效记忆，按更新时间倒序。
#[tauri::command]
pub async fn memory_list(
    state: State<'_, Arc<Core>>,
    scope: String,
    scope_key: String,
    limit: Option<u32>,
) -> Result<Vec<MemoryEntry>, String> {
    let scope = MemoryScope::parse(&scope);
    let scope_key = require_scope_key(scope_key)?;
    let limit = limit.map_or(DEFAULT_LIST_LIMIT, |value| value as usize);
    state.ai.memory_list(scope, &scope_key, limit).await.map_err(ai_command_error)
}

/// 列出一个标题的历史版本链（含被覆盖的旧值与墓碑），按写入顺序倒序。
#[tauri::command]
pub async fn memory_history(
    state: State<'_, Arc<Core>>,
    scope: String,
    scope_key: String,
    title: String,
    limit: Option<u32>,
) -> Result<Vec<MemoryEntry>, String> {
    let scope = MemoryScope::parse(&scope);
    let scope_key = require_scope_key(scope_key)?;
    let title = require_title(title)?;
    let limit = limit.map_or(DEFAULT_LIST_LIMIT, |value| value as usize);
    state.ai.memory_history(scope, &scope_key, &title, limit).await.map_err(ai_command_error)
}

/// 写入一条记忆；同作用域同标题改为更新，返回落库后的条目。
///
/// `agent_id` 只在 agent 作用域有意义，其余作用域允许空串；不在这里猜，
/// 交给核心层按作用域语义处理。
#[tauri::command]
pub async fn memory_write(
    state: State<'_, Arc<Core>>,
    scope: String,
    scope_key: String,
    agent_id: String,
    entry: NewMemory,
    source: String,
    trust: String,
    operator: Option<String>,
) -> Result<MemoryEntry, String> {
    let scope = MemoryScope::parse(&scope);
    let scope_key = require_scope_key(scope_key)?;
    let source = MemorySource::parse(&source);
    let trust = MemoryTrust::parse(&trust);
    let operator = normalize_operator(operator);
    state
        .ai
        .memory_write(scope, &scope_key, agent_id.trim(), entry, source, trust, &operator)
        .await
        .map_err(ai_command_error)
}

/// 软删一条记忆；返回核心层是否真的删掉了记录。
#[tauri::command]
pub async fn memory_delete(
    state: State<'_, Arc<Core>>,
    scope: String,
    scope_key: String,
    id: i64,
    operator: Option<String>,
) -> Result<bool, String> {
    let scope = MemoryScope::parse(&scope);
    let scope_key = require_scope_key(scope_key)?;
    let operator = normalize_operator(operator);
    state.ai.memory_delete(scope, &scope_key, id, &operator).await.map_err(ai_command_error)
}

/// 作用域键必须非空：run / agent / engagement / global 四种作用域都要有键，
/// 空键会把不同来源的记忆混到一行。
fn require_scope_key(scope_key: String) -> Result<String, String> {
    let trimmed = scope_key.trim();
    if trimmed.is_empty() {
        return Err(format!("{ERROR_INVALID_ARGS}: 缺少 scopeKey"));
    }
    Ok(trimmed.to_owned())
}

/// 历史查询必须带标题：历史链按标题聚合，空标题没有意义。
fn require_title(title: String) -> Result<String, String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(format!("{ERROR_INVALID_ARGS}: 缺少 title"));
    }
    Ok(trimmed.to_owned())
}

/// 操作员缺省回落 `local`；显式传入时去空白，空串同样回落。
fn normalize_operator(operator: Option<String>) -> String {
    operator
        .map(|raw| raw.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| SINGLE_OPERATOR.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空白作用域键必须在前置校验就拒绝，不能落成 `""` 去查库。
    #[test]
    fn require_scope_key_rejects_blank() {
        let error = require_scope_key("   ".to_owned()).expect_err("空键必须失败");
        assert!(error.starts_with(ERROR_INVALID_ARGS));
        assert_eq!(require_scope_key(" agent-7 ".to_owned()).expect("应成功"), "agent-7");
    }

    /// 空标题不能进入历史链查询。
    #[test]
    fn require_title_rejects_blank() {
        assert!(require_title("".to_owned()).is_err());
        assert_eq!(require_title("nginx 配置".to_owned()).expect("应成功"), "nginx 配置");
    }

    /// 操作员缺省与空串都回落 `local`。
    #[test]
    fn normalize_operator_falls_back_to_local() {
        assert_eq!(normalize_operator(None), SINGLE_OPERATOR);
        assert_eq!(normalize_operator(Some("  ".to_owned())), SINGLE_OPERATOR);
        assert_eq!(normalize_operator(Some(" alice ".to_owned())), "alice");
    }
}
