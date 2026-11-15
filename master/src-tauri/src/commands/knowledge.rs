//! 知识库命令：列表 / 蒸馏 / 批量入库 / 删除四条路径直调 `AiRuntime`。
//!
//! 前端契约见 `master/src/lib/knowledgeApi.ts`。旧 teamserver 的 REST 路由
//! (`GET /ai/knowledge`、`POST /ai/knowledge`、`DELETE /ai/knowledge/{id}`、
//! `POST /ai/sessions/{id}/distill`) 已经删除；本层只做参数归一与错误映射。
//!
//! 返回形状保持旧接口的「裸数组」：列表与批量入库直接返回 `KnowledgeEntry[]`，
//! 蒸馏返回 `DistillResult`，删除返回布尔值。这样前端不用再解一层信封，
//! 命令层也不会复制核心层的业务字段。
//!
//! 本层不碰数据库：`session_id` 合法性、同标题更新、候选过滤与可信度计算
//! 全部由 `smartlink_core::ai::knowledge` 负责。

use std::sync::Arc;

use smartlink_app::Core;
use smartlink_core::ai::{DistillResult, KnowledgeEntry, NewKnowledge};
use tauri::State;

use super::ai::{SINGLE_OPERATOR, ai_command_error};

/// 列表默认条数；与知识库页面原来的首屏请求保持一致。
///
/// 核心层会把值夹在 1..=200，命令层不重复实现上限，只负责给出缺省值。
const DEFAULT_LIST_LIMIT: usize = 100;

/// 参数错误码前缀；前端 `parseHttpError` 按 `CODE: 正文` 解析。
const ERROR_INVALID_ARGS: &str = "INVALID_ARGS";

/// 分页列出知识条目。
///
/// `query` 先去首尾空白；空串按「不过滤」处理，避免 SQL LIKE 被空条件收窄。
/// `limit` 缺省为 [`DEFAULT_LIST_LIMIT`]，显式传入时交给核心层夹取范围。
#[tauri::command]
pub async fn knowledge_list(
    state: State<'_, Arc<Core>>,
    query: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<KnowledgeEntry>, String> {
    let query = normalize_optional(query);
    let limit = normalize_limit(limit);
    state.ai.knowledge_list(query, limit).await.map_err(ai_command_error)
}

/// 蒸馏一个会话，只返回候选条目，不写库。
///
/// 空 `sessionId` 直接拒绝，避免把空串送进历史读取后才报一个更绕的错误；
/// `provider` / `model` 的空串等价于「由核心层选默认值」。
#[tauri::command]
pub async fn knowledge_distill(
    state: State<'_, Arc<Core>>,
    session_id: String,
    provider: Option<String>,
    model: Option<String>,
) -> Result<DistillResult, String> {
    let session_id = require_session_id(session_id)?;
    let provider = normalize_optional(provider);
    let model = normalize_optional(model);
    state.ai.distill(SINGLE_OPERATOR, &session_id, provider, model).await.map_err(ai_command_error)
}

/// 批量写入候选条目；同标题会更新原条目而不是新增。
///
/// `sessionId` 为空表示人工整理，不挂来源会话；此时按 `None` 落库。
#[tauri::command]
pub async fn knowledge_save(
    state: State<'_, Arc<Core>>,
    session_id: Option<String>,
    entries: Vec<NewKnowledge>,
) -> Result<Vec<KnowledgeEntry>, String> {
    let session_id = normalize_optional(session_id);
    state.ai.knowledge_insert(session_id, entries, SINGLE_OPERATOR).await.map_err(ai_command_error)
}

/// 删除一条知识；返回核心层是否真的删掉了记录。
#[tauri::command]
pub async fn knowledge_delete(state: State<'_, Arc<Core>>, id: i64) -> Result<bool, String> {
    state.ai.knowledge_delete(id).await.map_err(ai_command_error)
}

/// 空白串归一成 `None`；非空值顺手去掉首尾空白。
fn normalize_optional(value: Option<String>) -> Option<String> {
    value.map(|raw| raw.trim().to_owned()).filter(|text| !text.is_empty())
}

/// 缺省条数回落 100；显式值原样交给核心层夹取，不在命令层截断。
fn normalize_limit(limit: Option<u32>) -> usize {
    limit.map_or(DEFAULT_LIST_LIMIT, |value| value as usize)
}

/// 蒸馏必须带会话 ID；空串、纯空白都按参数错误拒绝。
fn require_session_id(session_id: String) -> Result<String, String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err(format!("{ERROR_INVALID_ARGS}: 缺少 sessionId"));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空白 query 不能落成 `Some("")`，否则会把列表查成全空。
    #[test]
    fn normalize_optional_drops_blank_text() {
        assert_eq!(normalize_optional(None), None);
        assert_eq!(normalize_optional(Some("   ".to_owned())), None);
        assert_eq!(normalize_optional(Some("  nginx  ".to_owned())), Some("nginx".to_owned()));
    }

    /// 缺省 limit 必须与页面首屏一致；显式值不在这里截断。
    #[test]
    fn normalize_limit_uses_page_default() {
        assert_eq!(normalize_limit(None), DEFAULT_LIST_LIMIT);
        assert_eq!(normalize_limit(Some(200)), 200);
        assert_eq!(normalize_limit(Some(1)), 1);
    }

    /// 空 sessionId 要在进入核心层前就报稳定错误码。
    #[test]
    fn require_session_id_rejects_blank() {
        let error = require_session_id("  ".to_owned()).expect_err("空串必须失败");
        assert!(error.starts_with(ERROR_INVALID_ARGS));
        assert!(error.contains("sessionId"));
        assert_eq!(require_session_id(" 42 ".to_owned()).expect("应成功"), "42");
    }
}
