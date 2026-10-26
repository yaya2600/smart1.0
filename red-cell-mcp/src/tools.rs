//! MCP 工具面：把 `ai-core` 的定义与返回信封翻译成 MCP 结构。
//!
//! 这一层只做字段改名（`input_schema` → `inputSchema`）与包装，
//! 不添加任何业务判断：参数校验、策略、审批与网络都在 `ai-core` 里。

use ai_core::policy::policy_for;
use ai_core::tool::{self, ToolDefinition, ToolImage};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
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
///
/// `write_tools=false` 时只列出只读工具：关闭开关后模型不该再看到写工具，
/// 否则它会反复尝试调用一个注定返回 `POLICY_DENIED` 的工具。
#[must_use]
pub fn list_result(write_tools: bool) -> Value {
    let tools: Vec<Value> = tool::definitions()
        .iter()
        .filter(|definition| {
            write_tools || policy_for(definition.name).is_some_and(|policy| policy.read_only)
        })
        .map(map_definition)
        .collect();
    json!({ "tools": tools })
}

/// 构造工具成功的 `result`。
///
/// 文本 JSON 必须保留：老客户端不认 `structuredContent`，
/// 只靠文本也能完整还原信封。截图额外附一个 MCP `image` content，
/// 图片字节只走这里，不塞进 JSON 信封。
#[must_use]
pub fn success_result(envelope: Value, image: Option<&ToolImage>) -> Value {
    let text = envelope.to_string();
    let mut content = vec![json!({ "type": "text", "text": text })];
    if let Some(image) = image {
        content.push(json!({
            "type": "image",
            "data": BASE64.encode(&image.data),
            "mimeType": image.mime_type,
        }));
    }
    json!({
        "content": content,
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
    fn list_result_exposes_seven_read_tools_and_six_write_tools() {
        let result = list_result(true);
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 13);
        for (index, tool) in tools.iter().enumerate() {
            let description = tool["description"].as_str().unwrap();
            if index < 7 {
                assert!(description.starts_with("只读"), "前 7 个工具必须是只读：{description}");
            } else {
                assert!(
                    description.contains("需要人工审批"),
                    "写工具必须写明需要人工审批：{description}"
                );
            }
            assert!(tool["inputSchema"].is_object(), "每个工具都必须带 inputSchema");
            assert_eq!(
                tool["inputSchema"]["additionalProperties"], false,
                "工具入参不允许透传未知字段"
            );
        }
    }

    #[test]
    fn list_result_hides_write_tools_when_switched_off() {
        let result = list_result(false);
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 7);
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            let policy = policy_for(name).expect("列出的工具必须有策略");
            assert!(policy.read_only, "write_tools=false 仍列出了写工具 {name}");
        }
    }

    #[test]
    fn success_result_keeps_text_and_structured_content() {
        let envelope = json!({"ok": true, "tool": "agent_list", "data": {}, "meta": {}});
        let result = success_result(envelope.clone(), None);

        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"], envelope);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), envelope);
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn success_result_appends_base64_image_content() {
        let envelope = json!({"ok": true, "tool": "screenshot", "data": {}, "meta": {}});
        let image =
            ToolImage { data: vec![0x89, 0x50, 0x4E, 0x47], mime_type: "image/png".to_owned() };
        let result = success_result(envelope, Some(&image));

        let content = result["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/png");
        assert_eq!(content[1]["data"], "iVBORw==");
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
