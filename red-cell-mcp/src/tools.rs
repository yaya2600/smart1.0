//! MCP 工具面：把 `ai-core` 的定义与返回信封翻译成 MCP 结构。
//!
//! 这一层只做字段改名（`input_schema` → `inputSchema`）与包装，
//! 不添加任何业务判断：参数校验、策略、网络都在 `ai-core` 里。

use ai_core::tool::{self, ToolDefinition};
use serde_json::{Value, json};

/// 把单个工具定义翻译成 MCP `Tool` 对象。
fn map_definition(definition: &ToolDefinition) -> Value {
    json!({
        "name": definition.name,
        "description": definition.description,
        "inputSchema": definition.input_schema,
    })
}

/// 构造 `tools/list` 的 `result`。
#[must_use]
pub fn list_result() -> Value {
    let tools: Vec<Value> = tool::definitions().iter().map(map_definition).collect();
    json!({ "tools": tools })
}

/// 构造工具成功的 `result`。
///
/// 文本 JSON 必须保留：老客户端不认 `structuredContent`，
/// 只靠文本也能完整还原信封。
#[must_use]
pub fn success_result(envelope: Value) -> Value {
    let text = envelope.to_string();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": envelope,
        "isError": false,
    })
}

/// 构造工具失败的 `result`：MCP 约定用 `isError` 表示工具执行失败。
#[must_use]
pub fn error_result(envelope: Value) -> Value {
    let text = envelope.to_string();
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": envelope,
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_result_exposes_five_read_only_tools() {
        let result = list_result();
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);
        for tool in tools {
            let description = tool["description"].as_str().unwrap();
            assert!(description.starts_with("只读"), "工具说明必须以“只读”开头：{description}");
            assert!(tool["inputSchema"].is_object(), "每个工具都必须带 inputSchema");
            assert_eq!(
                tool["inputSchema"]["additionalProperties"], false,
                "工具入参不允许透传未知字段"
            );
        }
    }

    #[test]
    fn success_result_keeps_text_and_structured_content() {
        let envelope = json!({"ok": true, "tool": "agent_list", "data": {}, "meta": {}});
        let result = success_result(envelope.clone());

        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"], envelope);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), envelope);
    }

    #[test]
    fn error_result_marks_is_error() {
        let envelope = json!({
            "ok": false,
            "tool": "agent_exec",
            "error": { "code": "NOT_FOUND", "message": "未知工具", "retryable": false }
        });
        let result = error_result(envelope);

        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["error"]["code"], "NOT_FOUND");
    }
}
