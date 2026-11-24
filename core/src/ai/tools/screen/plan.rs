//! `screen_plan` 的计划模型与入参解析。
//!
//! 为什么单独成文件：执行器在 `plan_run.rs`，这里只放纯数据与纯函数，
//! 不碰 Core、不碰 I/O，参数错误全部在门口拒绝，一步动作都不会发出。
//!
//! 边界：计划里不许有分支判断；有「如果弹窗就点否」的流程请走正常工具循环。

use serde_json::Value;

use crate::ai::types::ToolError;

use super::super::MAX_TASK_TIMEOUT_SECS;

/// 单次计划步数上限：再多就该拆成多次调用，避免一条脚本跑十几分钟。
pub(super) const MAX_PLAN_STEPS: usize = 32;
/// 单步默认等待上限：30 秒足够覆盖一次本地界面响应。
pub(super) const DEFAULT_STEP_TIMEOUT_SECS: u64 = 30;
/// 脚本格式说明，参数错误时原样带给模型。
const PLAN_HELP: &str = "计划格式：{\"steps\":[{\"action\":\"click|type|key|wait\",\"target\":\"目标\",\"expect\":\"等待条件\",\"timeout\":秒}]}；有分支的流程不要用本工具";

/// 一个步骤要做的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepAction {
    /// 点击远端桌面坐标（本轮只支持 `x,y` 像素，传控件名会明确报错）。
    Click,
    /// 在当前焦点处输入文本。
    Type,
    /// 按一次键或组合键，例如 `ctrl+esc`。
    Key,
    /// 只等待 `expect` 成立，不做任何动作。
    Wait,
}

impl StepAction {
    /// 解析动作名；不认识的一律当参数错误，避免跑到一半才发现拼错。
    fn parse(raw: &str, index: usize) -> Result<Self, ToolError> {
        match raw {
            "click" => Ok(Self::Click),
            "type" => Ok(Self::Type),
            "key" => Ok(Self::Key),
            "wait" => Ok(Self::Wait),
            other => Err(ToolError::invalid(format!(
                "第 {} 步的 `action` 不认识：`{other}`；{PLAN_HELP}",
                index + 1
            ))),
        }
    }

    /// 稳定名字：日志与回报都用它，避免 Debug 输出带类型前缀。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Type => "type",
            Self::Key => "key",
            Self::Wait => "wait",
        }
    }
}

/// 计划里的一步。
pub(super) struct Step {
    /// 按动作解释的字符串：`click` 是控件名或 `x,y`；`type` 是要输入的文本；
    /// `key` 是键名或组合键；`wait` 可留空。
    pub target: String,
    /// 要做的动作。
    pub action: StepAction,
    /// 成功条件；为空表示动作发出即算成功。
    pub expect: Option<String>,
    /// 本步等待上限，单位秒。
    pub timeout_secs: u64,
}

/// 一次固定流程。
pub(super) struct Plan {
    /// 按顺序执行的步骤。
    pub steps: Vec<Step>,
}

/// 解析 `screen_plan` 入参；任何一处不合法都在门口拒绝，一步都不执行。
pub(super) fn parse_plan(args: &Value) -> Result<Plan, ToolError> {
    let array = args
        .get("steps")
        .ok_or_else(|| ToolError::invalid(format!("缺少参数 `steps`；{PLAN_HELP}")))?
        .as_array()
        .ok_or_else(|| ToolError::invalid(format!("参数 `steps` 必须是数组；{PLAN_HELP}")))?;
    if array.len() > MAX_PLAN_STEPS {
        return Err(ToolError::invalid(format!(
            "计划最多 {MAX_PLAN_STEPS} 步，收到 {} 步；请拆成多次调用",
            array.len()
        )));
    }
    let mut steps = Vec::with_capacity(array.len());
    for (index, raw) in array.iter().enumerate() {
        steps.push(parse_step(index, raw)?);
    }
    Ok(Plan { steps })
}

/// 解析单步；键名未知也拒绝，防止 `timeout` 拼错后静默取默认值。
fn parse_step(index: usize, raw: &Value) -> Result<Step, ToolError> {
    let object = raw
        .as_object()
        .ok_or_else(|| ToolError::invalid(format!("第 {} 步必须是对象；{PLAN_HELP}", index + 1)))?;
    for key in object.keys() {
        if !matches!(key.as_str(), "action" | "target" | "expect" | "timeout") {
            return Err(ToolError::invalid(format!(
                "第 {} 步出现未知字段 `{key}`；{PLAN_HELP}",
                index + 1
            )));
        }
    }
    let action = StepAction::parse(&required_text(object, "action", index)?, index)?;
    let target = optional_text(object, "target", index)?.unwrap_or_default();
    if target.is_empty() && action != StepAction::Wait {
        return Err(ToolError::invalid(format!(
            "第 {} 步的 `target` 不能为空；{PLAN_HELP}",
            index + 1
        )));
    }
    let expect = optional_text(object, "expect", index)?;
    let timeout_secs = optional_timeout(object, "timeout", index)?;
    Ok(Step { target, action, expect, timeout_secs })
}

/// 读取必填字符串字段；trim 后为空同样视为缺失。
fn required_text(
    object: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<String, ToolError> {
    optional_text(object, key, index)?.ok_or_else(|| {
        ToolError::invalid(format!("第 {} 步缺少非空字符串 `{key}`；{PLAN_HELP}", index + 1))
    })
}

/// 读取可选字符串：缺失、`null`、空串都当作「没有」。
fn optional_text(
    object: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<Option<String>, ToolError> {
    let Some(value) = object.get(key) else { return Ok(None) };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| ToolError::invalid(format!("第 {} 步的 `{key}` 必须是字符串", index + 1)))?
        .trim();
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// 读取单步超时：缺省 30 秒，范围 1..=600，越界在入口拒绝。
fn optional_timeout(
    object: &serde_json::Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<u64, ToolError> {
    let Some(value) = object.get(key) else { return Ok(DEFAULT_STEP_TIMEOUT_SECS) };
    if value.is_null() {
        return Ok(DEFAULT_STEP_TIMEOUT_SECS);
    }
    let raw = value.as_u64().ok_or_else(|| {
        ToolError::invalid(format!(
            "第 {} 步的 `{key}` 必须是 1..={MAX_TASK_TIMEOUT_SECS} 的整数秒",
            index + 1
        ))
    })?;
    if raw == 0 || raw > MAX_TASK_TIMEOUT_SECS {
        return Err(ToolError::invalid(format!(
            "第 {} 步的 `{key}` 超出范围 1..={MAX_TASK_TIMEOUT_SECS}，收到 {raw}",
            index + 1
        )));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// 三条合法步骤应原样解析；缺省 timeout 取 30 秒。
    #[test]
    fn parses_valid_plan_and_defaults() {
        let plan = parse_plan(&json!({ "steps": [
            { "action": "click", "target": "开始菜单", "expect": "菜单展开" },
            { "action": "type", "target": "cmd" },
            { "action": "key", "target": "Enter", "timeout": 5 }
        ] }))
        .expect("合法计划");
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.steps[0].action, StepAction::Click);
        assert_eq!(plan.steps[1].expect, None);
        assert_eq!(plan.steps[1].timeout_secs, DEFAULT_STEP_TIMEOUT_SECS);
        assert_eq!(plan.steps[2].timeout_secs, 5);
        assert_eq!(plan.steps[2].action.as_str(), "key");
    }

    /// 超时越界、未知 action、未知字段、缺 steps 都在入口拒绝。
    #[test]
    fn rejects_bad_params_before_execution() {
        for bad in [
            json!({}),
            json!({ "steps": "不是数组" }),
            json!({ "steps": [1] }),
            json!({ "steps": [{ "action": "click", "target": "开始", "timeout": 0 }] }),
            json!({ "steps": [{ "action": "click", "target": "开始", "timeout": 601 }] }),
            json!({ "steps": [{ "action": "click", "target": "开始", "timeout": "5" }] }),
            json!({ "steps": [{ "action": "fly", "target": "开始" }] }),
            json!({ "steps": [{ "action": "click" }] }),
            json!({ "steps": [{ "action": "click", "target": "开始", "timeoutSecs": 5 }] }),
        ] {
            assert!(parse_plan(&bad).is_err(), "应拒绝 {bad}");
        }
        assert!(parse_plan(&json!({ "steps": [{ "action": "wait", "expect": "稳定" }] })).is_ok());
    }

    /// 步数上限：32 步通过，33 步拒绝。
    #[test]
    fn enforces_step_limit() {
        let steps = |count: usize| json!({ "steps": (0..count).map(|_| json!({ "action": "wait", "expect": "稳定" })).collect::<Vec<_>>() });
        assert!(parse_plan(&steps(MAX_PLAN_STEPS)).is_ok());
        assert!(parse_plan(&steps(MAX_PLAN_STEPS + 1)).is_err());
    }
}
