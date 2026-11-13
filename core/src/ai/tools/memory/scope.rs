//! 记忆工具的参数解析：作用域、可信度与作用域键。
//!
//! 单独成文件是因为这三件事共同决定「一条记忆落到哪张桶」，
//! 写错比查询失败更难发现；放一起便于对照阅读与集中测试。

use super::{Args, ToolContext};
use crate::ai::memory::{MemoryScope, MemoryTrust};
use crate::ai::types::ToolError;

/// engagement 作用域固定键：v1 不按交战分桶。
pub const ENGAGEMENT_SCOPE_KEY: &str = "default";
/// global 作用域固定键：跨项目知识只有一个桶，与具体交战无关。
pub const GLOBAL_SCOPE_KEY: &str = "default";

/// 读取 `scope` 参数；缺省按 `run` 处理，未知值直接报错。
///
/// 不做静默降级：把本该写进 engagement 的内容落到 run，run 结束会被清掉，
/// 模型却以为记下了，这类「记了个空」比直接报错更难排查。
pub fn read_scope(reader: &Args<'_>) -> Result<MemoryScope, ToolError> {
    match reader.optional_str("scope")? {
        None => Ok(MemoryScope::Run),
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            // 外部文档用 session / project 称呼 run / engagement；落库仍用旧值。
            "run" | "session" => Ok(MemoryScope::Run),
            "agent" => Ok(MemoryScope::Agent),
            "engagement" | "project" => Ok(MemoryScope::Engagement),
            "global" => Ok(MemoryScope::Global),
            other => Err(ToolError::invalid(format!(
                "参数 `scope` 只能是 run(session) / agent / engagement(project) / global，收到 {other:?}"
            ))),
        },
    }
}

/// 读取 `trust` 参数；缺省按不可信处理，未知值报错。
///
/// 与 [`MemoryTrust::parse`] 的宽松解析不同：入口处必须明确，避免模型
/// 拼错一个字母就把攻击者可控的内容升格成「事实」。
pub fn read_trust(reader: &Args<'_>) -> Result<MemoryTrust, ToolError> {
    match reader.optional_str("trust")?.map(str::to_ascii_lowercase).as_deref() {
        None | Some("untrusted") => Ok(MemoryTrust::Untrusted),
        Some("trusted") => Ok(MemoryTrust::Trusted),
        Some(other) => Err(ToolError::invalid(format!(
            "参数 `trust` 只能是 trusted / untrusted，收到 {other:?}"
        ))),
    }
}

/// 决定本次调用落在哪个作用域键上。
///
/// 优先级：显式 `scope_key` > 服务端注入的 run_id > engagement 默认桶。
/// `agent` 没有可推导的默认值，必须显式给出。
pub fn resolve_scope_key(
    reader: &Args<'_>,
    context: &ToolContext<'_>,
    scope: MemoryScope,
) -> Result<String, ToolError> {
    if let Some(explicit) = reader.optional_str("scope_key")? {
        return Ok(explicit.to_owned());
    }
    match scope {
        MemoryScope::Run => {
            if context.run_id.trim().is_empty() {
                Err(ToolError::invalid("run 作用域缺少 scope_key，且服务端未注入 run_id"))
            } else {
                Ok(context.run_id.to_owned())
            }
        }
        MemoryScope::Agent => {
            Err(ToolError::invalid("agent 作用域必须显式传 `scope_key`（目标 agent ID）"))
        }
        MemoryScope::Engagement => Ok(ENGAGEMENT_SCOPE_KEY.to_owned()),
        // global 与 engagement 一样只有一个固定桶，不按 agent 或交战分桶。
        MemoryScope::Global => Ok(GLOBAL_SCOPE_KEY.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 合法取值逐条解析；`agent` / `engagement` 不得落到 run。
    #[test]
    fn scope_parser_accepts_documented_values() {
        let args = json!({ "scope": "agent" });
        assert_eq!(read_scope(&Args::new(&args)).expect("agent"), MemoryScope::Agent);
        let args = json!({ "scope": "Engagement" });
        assert_eq!(read_scope(&Args::new(&args)).expect("大小写不敏感"), MemoryScope::Engagement);
        // 外部别名必须落到同一个落库值。
        let args = json!({ "scope": "session" });
        assert_eq!(read_scope(&Args::new(&args)).expect("session 别名"), MemoryScope::Run);
        let args = json!({ "scope": "project" });
        assert_eq!(read_scope(&Args::new(&args)).expect("project 别名"), MemoryScope::Engagement);
        let args = json!({ "scope": "global" });
        assert_eq!(read_scope(&Args::new(&args)).expect("global"), MemoryScope::Global);
        let args = json!({});
        assert_eq!(read_scope(&Args::new(&args)).expect("缺省"), MemoryScope::Run);
    }

    /// 未知作用域必须报错，不能静默降级成 run。
    #[test]
    fn scope_parser_rejects_unknown_value() {
        let args = json!({ "scope": "galaxy" });
        assert_eq!(read_scope(&Args::new(&args)).expect_err("未知作用域").code, "INVALID_ARGS");
    }

    /// 可信度只认 trusted / untrusted；拼错要报错。
    #[test]
    fn trust_parser_is_strict() {
        let trusted = json!({ "trust": "trusted" });
        assert_eq!(read_trust(&Args::new(&trusted)).expect("trusted"), MemoryTrust::Trusted);
        let defaulted = json!({});
        assert_eq!(read_trust(&Args::new(&defaulted)).expect("缺省"), MemoryTrust::Untrusted);
        let typo = json!({ "trust": "trust" });
        assert_eq!(read_trust(&Args::new(&typo)).expect_err("拼错").code, "INVALID_ARGS");
    }

    /// 作用域键解析：显式优先，run 回落到 run_id，agent 必须显式给键。
    #[test]
    fn scope_key_resolution_order() {
        let context = ToolContext::new("test-key", 1024).with_memory(None, "run-7");
        let explicit = json!({ "scope": "agent", "scope_key": "ABCD1234" });
        assert_eq!(
            resolve_scope_key(&Args::new(&explicit), &context, MemoryScope::Agent).expect("显式键"),
            "ABCD1234"
        );
        let run = json!({});
        assert_eq!(
            resolve_scope_key(&Args::new(&run), &context, MemoryScope::Run).expect("run_id"),
            "run-7"
        );
        assert_eq!(
            resolve_scope_key(&Args::new(&run), &context, MemoryScope::Engagement).expect("默认桶"),
            ENGAGEMENT_SCOPE_KEY
        );
        assert_eq!(
            resolve_scope_key(&Args::new(&run), &context, MemoryScope::Global)
                .expect("global 默认桶"),
            GLOBAL_SCOPE_KEY
        );
        assert_eq!(
            resolve_scope_key(&Args::new(&run), &context, MemoryScope::Agent)
                .expect_err("agent 无默认键")
                .code,
            "INVALID_ARGS"
        );
    }
}
