//! skill_list / skill_read / skill_write / skill_delete 的单进程直调实现。
//!
//! 为什么在这层拆 `SkillError`：核心注册表用「稳定错误码 + 中文原因」表达失败，
//! 工具面只认 `ToolError`。拿 `Display` 拼串再 split 会把原因里的冒号当分隔符，
//! 直接读字段没有这个隐患。文件读写、体积闸、历史版本全在核心侧，这里只做转发，
//! 不碰 Tauri、不开 HTTP，与其它域分发保持同一形状。

use serde_json::{Value, json};
use smartlink_core::ai::SkillError;
use smartlink_core::ai::tools::runtime::CoreCommand;
use smartlink_core::ai::types::ToolError;

use super::Core;

/// 核心侧复合结构序列化失败时的错误码；出现即代码 bug，不是用户输入问题。
const SERIALIZE_FAILED: &str = "SERIALIZE_FAILED";
/// 分发函数收到非 skill 命令时的错误码，防止静默吞掉错误命令。
const INTERNAL_ERROR: &str = "INTERNAL";

/// 把核心侧 `{code, message}` 原样拆成 `ToolError`；不经过 `Display`。
fn skill_error(error: SkillError) -> ToolError {
    ToolError::api(error.code, error.message)
}

/// 把 `SkillListing` / `SkillWriteOutcome` 这类可直接序列化的回执转成 JSON。
fn to_value<T: serde::Serialize>(value: &T, what: &str) -> Result<Value, ToolError> {
    serde_json::to_value(value)
        .map_err(|error| ToolError::api(SERIALIZE_FAILED, format!("序列化{what}失败：{error}")))
}

/// skill 四个命令的分发入口。
pub(super) async fn dispatch(core: &Core, command: CoreCommand) -> Result<Value, ToolError> {
    match command {
        CoreCommand::SkillList => to_value(&core.ai.skills_listing().await, "技能列表"),
        CoreCommand::SkillRead { name } => {
            let content = core.ai.skill_read(&name).await.map_err(skill_error)?;
            // chars 让模型判断是否被截断；字节数对多字节中文没有直观意义。
            Ok(json!({ "name": name, "chars": content.chars().count(), "content": content }))
        }
        CoreCommand::SkillWrite { name, content } => {
            let outcome = core.ai.skill_write(&name, &content).await.map_err(skill_error)?;
            to_value(&outcome, "写入回执")
        }
        CoreCommand::SkillDelete { name } => {
            let removed = core.ai.skill_delete(&name).await.map_err(skill_error)?;
            Ok(json!({ "name": name, "removed": removed }))
        }
        other => Err(ToolError::api(INTERNAL_ERROR, format!("skills 分发收到意外命令：{other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空注册表下列表必须返回空数组，而不是报错或 panic。
    #[tokio::test]
    async fn skill_list_on_empty_registry_returns_empty_list() {
        let core = Core::new_for_test().await;
        let value = dispatch(&core, CoreCommand::SkillList).await.expect("空注册表列表应成功");
        assert_eq!(value["skills"], json!([]), "空注册表不应有技能");
        assert!(value["invalid"].is_array(), "invalid 必须是数组");
        assert!(value["root"].is_null(), "测试注册表没有绑定根目录");
    }

    /// 空注册表读技能必须报核心侧的 SKILL_NOT_FOUND，错误码不被改写。
    #[tokio::test]
    async fn skill_read_on_empty_registry_reports_not_found() {
        let core = Core::new_for_test().await;
        let error = dispatch(&core, CoreCommand::SkillRead { name: "demo".into() })
            .await
            .expect_err("空注册表没有该技能");
        assert_eq!(error.code, "SKILL_NOT_FOUND");
    }
}
