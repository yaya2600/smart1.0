//! `skill_list` / `skill_read` / `skill_write` / `skill_delete` 的参数薄壳。
//!
//! 为什么这里只做「解析参数 → 组 [`CoreCommand`]」：skill 文件的读写规则
//! （名字校验、体积闸、历史版本、原子替换）全在核心注册表里，工具层再实现
//! 一遍只会两处漂移。`SkillError` 也由装配层拆成码 + 中文原因，这里拿到的
//! 已经是 [`ToolError`]，原样上抛即可。
//!
//! 分层上本文件属于 L4：不碰文件系统、不开 socket，只认 [`CoreDispatch`]。

use serde_json::Value;

use super::super::types::{ToolError, ToolOutcome};
use super::Args;
use super::runtime::{CoreCommand, CoreDispatch};

/// 参数名：技能目录名，同时也是 `SKILL.md` 所在目录名。
const ARG_NAME: &str = "name";
/// 参数名：整份 `SKILL.md` 原文（含 front matter）。
const ARG_CONTENT: &str = "content";

/// `skill_list`：列出本地 skills；没有参数。
pub async fn run_list(core: &dyn CoreDispatch) -> Result<ToolOutcome, ToolError> {
    let value = core.dispatch(CoreCommand::SkillList).await?;
    Ok(ToolOutcome::text(value))
}

/// `skill_read`：读取一个技能的 `SKILL.md` 全文。
pub async fn run_read(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let name = Args::new(args).required_str(ARG_NAME)?.to_owned();
    let value = core.dispatch(CoreCommand::SkillRead { name }).await?;
    Ok(ToolOutcome::text(value))
}

/// `skill_write`：新建或整文件覆盖一个技能。
///
/// 正文用 `required_raw_str` 读取：`SKILL.md` 首行必须是 front matter 的
/// `---`，前后空白都属于文件内容，trim 掉会让解析失败。
pub async fn run_write(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let name = reader.required_str(ARG_NAME)?.to_owned();
    let content = reader.required_raw_str(ARG_CONTENT)?.to_owned();
    let value = core.dispatch(CoreCommand::SkillWrite { name, content }).await?;
    Ok(ToolOutcome::text(value))
}

/// `skill_delete`：删除一个技能；核心侧是归档旧版本后移走 `SKILL.md`。
pub async fn run_delete(core: &dyn CoreDispatch, args: &Value) -> Result<ToolOutcome, ToolError> {
    let name = Args::new(args).required_str(ARG_NAME)?.to_owned();
    let value = core.dispatch(CoreCommand::SkillDelete { name }).await?;
    Ok(ToolOutcome::text(value))
}
