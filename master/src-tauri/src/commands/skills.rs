//! 技能读写命令：列表 / 读全文 / 写（含历史版本）/ 删除。
//!
//! 契约见 `master/src/lib/skillsApi.ts`。四条规定全部直调 `AiRuntime` 上
//! 的技能封装，命令层只做参数透传、错误映射与返回形状拼装，不复制业务逻辑。
//!
//! 错误统一成 `CODE: 中文原因`（核心层 `SkillError` 的 Display 就是该格式），
//! 前端按首个冒号前的内容分支；不额外包一层信封，保持与旧接口一致的裸结构。

use std::sync::Arc;

use smartlink_app::Core;
use smartlink_core::ai::{SkillError, SkillSummary};
use tauri::State;

/// 核心层错误直接转字符串；格式即 `CODE: message`，不再改写。
fn skill_error(error: SkillError) -> String {
    error.to_string()
}

/// 技能摘要的公共字段；`updatedAt` 在 master 侧没有时间库，统一给 null。
///
/// `sizeBytes` 现读文件元数据：注册表里不存体积，且技能可能刚被外部改动。
fn skill_view(summary: &SkillSummary) -> serde_json::Value {
    let size_bytes = std::fs::metadata(&summary.path).map(|meta| meta.len()).unwrap_or(0);
    serde_json::json!({
        "name": summary.name,
        "description": summary.description,
        "risk": summary.risk.as_str(),
        "sizeBytes": size_bytes,
        "updatedAt": serde_json::Value::Null,
    })
}

/// 列出 skills/ 下所有可加载技能；返回裸数组，对应 `SkillView[]`。
#[tauri::command]
pub async fn skill_list(state: State<'_, Arc<Core>>) -> Result<serde_json::Value, String> {
    let listing = state.ai.skills_listing().await;
    let views: Vec<serde_json::Value> = listing.skills.iter().map(skill_view).collect();
    Ok(serde_json::Value::Array(views))
}

/// 读一个技能的 `SKILL.md` 全文；返回 `SkillDetail`。
#[tauri::command]
pub async fn skill_read(
    state: State<'_, Arc<Core>>,
    name: String,
) -> Result<serde_json::Value, String> {
    let content = state.ai.skill_read(&name).await.map_err(skill_error)?;
    let listing = state.ai.skills_listing().await;
    let summary = listing.skills.iter().find(|skill| skill.name == name.trim());
    // 读完立刻取摘要：即便注册表里找不到，也照样把正文返回给编辑器，
    // 避免“能读到内容却报不存在”的自相矛盾。
    let (description, risk, path) = match summary {
        Some(summary) => (summary.description.clone(), summary.risk.as_str(), summary.path.clone()),
        None => (String::new(), "read", String::new()),
    };
    Ok(serde_json::json!({
        "name": name,
        "description": description,
        "risk": risk,
        "sizeBytes": content.len(),
        "updatedAt": serde_json::Value::Null,
        "path": path,
        "content": content,
    }))
}

/// 新建或覆盖技能；覆盖前由核心层自动留历史版本。
///
/// 返回是 `SkillDetail` 的超集：额外带上 `bytes` 与前后哈希，前端可忽略。
#[tauri::command]
pub async fn skill_write(
    state: State<'_, Arc<Core>>,
    name: String,
    content: String,
) -> Result<serde_json::Value, String> {
    let outcome = state.ai.skill_write(&name, &content).await.map_err(skill_error)?;
    let listing = state.ai.skills_listing().await;
    let summary = listing.skills.iter().find(|skill| skill.name == outcome.name);
    let (description, risk, path) = match summary {
        Some(summary) => (summary.description.clone(), summary.risk.as_str(), summary.path.clone()),
        None => (String::new(), "read", String::new()),
    };
    Ok(serde_json::json!({
        "ok": true,
        "name": outcome.name,
        "description": description,
        "risk": risk,
        "sizeBytes": outcome.bytes,
        "updatedAt": serde_json::Value::Null,
        "path": path,
        "content": content,
        "bytes": outcome.bytes,
        "sha256_before": outcome.sha256_before,
        "sha256_after": outcome.sha256_after,
    }))
}

/// 删除一个技能；不做二次确认，调用即视为用户已确认。
#[tauri::command]
pub async fn skill_delete(state: State<'_, Arc<Core>>, name: String) -> Result<bool, String> {
    state.ai.skill_delete(&name).await.map_err(skill_error)
}
