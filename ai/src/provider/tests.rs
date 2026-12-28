//! provider 适配层测试：流式与整包一致、mock 回放、密钥不落日志。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::mock::MockTurn;
use super::*;
use crate::types::{ChatMessage, ToolCall};

/// 测试路由：请求路径 → (Content-Type, 响应体)。
type TestRoute = (&'static str, (&'static str, String));

/// 起一个只监听回环的极简 HTTP/1.1 服务。
///
/// 这里刻意不引入任何 Web 框架：core 的生产依赖里不能出现 HTTP 服务端，
/// 测试只需要按路径回固定字节即可。端口由系统分配，避免并发测试抢占固定端口。
async fn serve(routes: Vec<TestRoute>) -> String {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("应能绑定回环端口");
    let addr = listener.local_addr().expect("应能读取本地地址");
    let routes: Arc<HashMap<&'static str, (&'static str, String)>> =
        Arc::new(routes.into_iter().collect());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                // 监听器被回收时直接结束后台任务。
                break;
            };
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                // 读到空行为止：头部到齐即可确定路径，请求体内容与本测试无关。
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 1024];
                loop {
                    let Ok(read) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buffer);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (content_type, body) = routes
                    .get(path)
                    .cloned()
                    .unwrap_or_else(|| ("text/plain", "not found".to_owned()));
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// 统一构造 OpenAI 客户端参数。
fn openai_config(base_url: String) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::OpenAi,
        base_url,
        api_key: "sk-test-secret".to_owned(),
        max_tokens: 1024,
    }
}

/// Anthropic 客户端参数。
fn anthropic_config(base_url: String) -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::Anthropic,
        base_url,
        api_key: "sk-ant-secret".to_owned(),
        max_tokens: 1024,
    }
}

/// OpenAI 流式与整包必须聚合成同一条回复。
#[tokio::test]
async fn openai_streaming_and_full_body_agree() {
    let base = serve(vec![
        (
            "/stream/chat/completions",
            (
                "text/event-stream",
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"hello \"},\"index\":0}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"世界\"},\"index\":0}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"agent_exec\",\"arguments\":\"{\\\"agent\\\":\"}}]},\"index\":0}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"index\":0}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\",\"index\":0}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_owned(),
            ),
        ),
        (
            "/full/chat/completions",
            (
                "application/json",
                json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": "hello 世界",
                            "tool_calls": [{
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "agent_exec", "arguments": "{\"agent\":1}" }
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
                })
                .to_string(),
            ),
        ),
    ])
    .await;

    let messages = vec![ChatMessage::user_text("执行 whoami")];
    let mut streamed_text = String::new();
    let streamed = {
        let client = ProviderClient::new(openai_config(format!("{base}/stream"))).expect("客户端");
        client
            .complete_turn(
                "test-model",
                "system",
                &messages,
                &[],
                false,
                &mut |text| streamed_text.push_str(text),
                &mut |_| {},
            )
            .await
            .expect("流式请求应成功")
    };
    let full = {
        let client = ProviderClient::new(openai_config(format!("{base}/full"))).expect("客户端");
        client
            .complete_turn("test-model", "system", &messages, &[], false, &mut |_| {}, &mut |_| {})
            .await
            .expect("整包请求应成功")
    };

    assert_eq!(streamed_text, "hello 世界");
    assert_eq!(streamed.text, full.text);
    assert_eq!(streamed.usage, full.usage);
    assert_eq!(streamed.stop_reason, full.stop_reason);
    assert_eq!(streamed.tool_calls.len(), 1);
    assert_eq!(streamed.tool_calls[0].id, full.tool_calls[0].id);
    assert_eq!(streamed.tool_calls[0].name, full.tool_calls[0].name);
    assert_eq!(streamed.tool_calls[0].input, full.tool_calls[0].input);
}

/// Anthropic 流式与整包同样必须一致。
#[tokio::test]
async fn anthropic_streaming_and_full_body_agree() {
    let base = serve(vec![
        (
            "/stream/messages",
            (
                "text/event-stream",
                concat!(
                    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello 世界\"}}\n\n",
                    "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"agent_exec\",\"input\":{}}}\n\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"agent\\\":1}\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":5}}\n\n"
                )
                .to_owned(),
            ),
        ),
        (
            "/full/messages",
            (
                "application/json",
                json!({
                    "content": [
                        { "type": "text", "text": "hello 世界" },
                        { "type": "tool_use", "id": "call_1", "name": "agent_exec", "input": { "agent": 1 } }
                    ],
                    "usage": { "input_tokens": 10, "output_tokens": 5 },
                    "stop_reason": "tool_use"
                })
                .to_string(),
            ),
        ),
    ])
    .await;

    let messages = vec![ChatMessage::user_text("执行 whoami")];
    let mut streamed_text = String::new();
    let streamed = {
        let client =
            ProviderClient::new(anthropic_config(format!("{base}/stream"))).expect("客户端");
        client
            .complete_turn(
                "test-model",
                "system",
                &messages,
                &[],
                false,
                &mut |text| streamed_text.push_str(text),
                &mut |_| {},
            )
            .await
            .expect("流式请求应成功")
    };
    let full = {
        let client = ProviderClient::new(anthropic_config(format!("{base}/full"))).expect("客户端");
        client
            .complete_turn("test-model", "system", &messages, &[], false, &mut |_| {}, &mut |_| {})
            .await
            .expect("整包请求应成功")
    };

    assert_eq!(streamed_text, "hello 世界");
    assert_eq!(streamed.text, full.text);
    assert_eq!(streamed.usage, full.usage);
    assert_eq!(streamed.stop_reason, full.stop_reason);
    assert_eq!(streamed.tool_calls.len(), 1);
    assert_eq!(streamed.tool_calls[0].input, full.tool_calls[0].input);
}

/// mock provider 按脚本逐轮返回，文本仍走增量回调。
#[tokio::test]
async fn mock_provider_replays_script_with_streaming() {
    let client = ProviderClient::new_mock(vec![
        MockTurn::tool("agent_exec", "call-1", json!({ "agent": 7 }), 11, 3),
        MockTurn::text("完成", 5, 2),
    ]);

    let mut first_text = String::new();
    let first = client
        .complete_turn(
            "mock",
            "system",
            &[],
            &[],
            true,
            &mut |text| first_text.push_str(text),
            &mut |_| {},
        )
        .await
        .expect("第一轮应成功");
    assert!(first_text.is_empty(), "纯工具轮没有正文");
    assert_eq!(first.tool_calls[0].id, "call-1");
    assert_eq!(first.tool_calls[0].input["agent"], json!(7));

    let mut second_text = String::new();
    let second = client
        .complete_turn(
            "mock",
            "system",
            &[],
            &[],
            false,
            &mut |text| second_text.push_str(text),
            &mut |_| {},
        )
        .await
        .expect("第二轮应成功");
    assert_eq!(second_text, "完成");
    assert_eq!(second.text, "完成");
    assert_eq!(second.usage.input_tokens, 5);

    assert!(
        client
            .complete_turn("mock", "system", &[], &[], false, &mut |_| {}, &mut |_| {})
            .await
            .is_err(),
        "脚本用尽必须失败而不是返回空回复"
    );
}

/// 能力矩阵只暴露协议确实支持的能力。
#[test]
fn capabilities_are_conservative_for_openai_compat() {
    let openai = ProviderKind::OpenAi.capabilities();
    assert!(openai.tool_calling);
    assert!(!openai.vision, "OpenAI 兼容网关默认不能假设支持图片");
    assert!(ProviderKind::Anthropic.capabilities().vision);
    assert!(ProviderKind::Mock.capabilities().vision);
}

/// Debug 输出必须脱敏，避免 `{:?}` 进日志泄漏密钥。
#[test]
fn provider_config_debug_redacts_api_key() {
    let config = ProviderConfig {
        kind: ProviderKind::OpenAi,
        base_url: "https://example.invalid/v1".to_owned(),
        api_key: "sk-super-secret".to_owned(),
        max_tokens: 100,
    };
    let rendered = format!("{config:?}");
    assert!(!rendered.contains("sk-super-secret"), "Debug 输出泄漏了密钥：{rendered}");
    assert!(rendered.contains("redacted"));
}

/// 参数错误信息同样不能带出密钥。
#[test]
fn config_error_does_not_leak_api_key() {
    let error = ProviderClient::new(ProviderConfig {
        kind: ProviderKind::OpenAi,
        base_url: String::new(),
        api_key: "sk-super-secret".to_owned(),
        max_tokens: 100,
    })
    .expect_err("空 base_url 应失败");
    assert!(!error.to_string().contains("sk-super-secret"));
}

/// 工具调用分片在流式里必须按 index 合并，不因交错帧错位。
#[test]
fn openai_accumulator_merges_interleaved_tool_deltas() {
    let mut acc = super::openai::Accumulator::default();
    let mut sink = |_: &str| {};
    let mut think = |_: &str| {};
    for payload in [
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"x","arguments":"{\"p\":1}"}}]},"index":0}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"y","arguments":"{}"}}]},"index":0}]}"#,
    ] {
        acc.apply(payload, &mut sink, &mut think).expect("帧应可解析");
    }
    let turn = acc.finish().expect("应聚合成功");
    assert_eq!(turn.tool_calls.len(), 2);
    assert_eq!(turn.tool_calls[0].name, "x");
    assert_eq!(turn.tool_calls[1].name, "y");
}

/// `AssistantTurn` 比较辅助：工具调用按顺序逐字段比对。
#[allow(dead_code)]
fn same_calls(left: &AssistantTurn, right: &AssistantTurn) -> bool {
    left.tool_calls.len() == right.tool_calls.len()
        && left
            .tool_calls
            .iter()
            .zip(&right.tool_calls)
            .all(|(a, b)| a.id == b.id && a.name == b.name && a.input == b.input)
}

/// 确保测试里用到的类型没有意外变化。
#[allow(dead_code)]
fn assert_tool_shape(call: &ToolCall) -> Option<&Value> {
    Some(&call.input)
}

/// 账号池耗尽的 503 必须被识别出来，并给出中文处置建议。
///
/// 回归依据：`smartlink-vh5jz` 里网关返回 `no usable account for realm 'cn'`，
/// 旧实现只当成普通 5xx 重试三次、耗时 15 秒，前端一直显示「正在重试」。
#[test]
fn pool_exhausted_503_is_recognised_and_not_retried() {
    let error = ProviderError::Status {
        status: 503,
        body: "no usable account for realm 'cn'".to_owned(),
        retry_after_ms: None,
    };
    assert!(error.is_pool_exhausted());
    // 快速失败：这类错误不进重试队列。
    assert!(!is_retryable(&error));
    let message = error.operator_message();
    assert!(message.contains("上游模型池不可用"), "实际文案：{message}");
    assert!(message.contains("切换"), "文案要给操作员出路：{message}");
}

/// 不带账号语义的 503 仍按普通上游错误处理：保留原始返回体，继续重试。
#[test]
fn plain_503_keeps_original_message_and_stays_retryable() {
    let error = ProviderError::Status {
        status: 503,
        body: "service unavailable".to_owned(),
        retry_after_ms: None,
    };
    assert!(!error.is_pool_exhausted());
    assert!(is_retryable(&error));
    assert_eq!(error.operator_message(), error.to_string());
}

/// 鉴权失败与限流各有独立文案，且都保留状态码方便核对。
#[test]
fn auth_and_rate_limit_have_dedicated_hints() {
    let auth = ProviderError::Status {
        status: 401,
        body: "invalid api key".to_owned(),
        retry_after_ms: None,
    };
    assert!(auth.operator_message().contains("HTTP 401"));
    assert!(auth.operator_message().contains("AI Key"));

    let limited = ProviderError::Status {
        status: 429,
        body: "slow down".to_owned(),
        retry_after_ms: Some(2500),
    };
    assert!(limited.operator_message().contains("HTTP 429"));
    // 限流是短时现象，仍然值得重试，且退避时长优先遵循 Retry-After。
    assert!(is_retryable(&limited));
    assert_eq!(retry_delay_ms(1, &limited), 2500);
}

/// Retry-After 头支持整数秒、浮点秒与 retry-after-ms，并受 30 秒上限保护。
#[test]
fn parse_retry_after_header_supports_ms_seconds_and_caps_extremes() {
    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

    let mut h_ms = HeaderMap::new();
    h_ms.insert("retry-after-ms", HeaderValue::from_static("1500"));
    h_ms.insert(RETRY_AFTER, HeaderValue::from_static("9"));
    assert_eq!(parse_retry_after_ms(&h_ms), Some(1500), "优先使用更精细的 retry-after-ms");

    let mut h_sec = HeaderMap::new();
    h_sec.insert(RETRY_AFTER, HeaderValue::from_static("5"));
    assert_eq!(parse_retry_after_ms(&h_sec), Some(5_000));

    let mut h_float = HeaderMap::new();
    h_float.insert(RETRY_AFTER, HeaderValue::from_static("1.25"));
    assert_eq!(parse_retry_after_ms(&h_float), Some(1_250));

    let mut h_huge = HeaderMap::new();
    h_huge.insert(RETRY_AFTER, HeaderValue::from_static("3600"));
    assert_eq!(parse_retry_after_ms(&h_huge), Some(MAX_RETRY_AFTER_MS), "超大值必须夹紧到上限");

    let mut h_bad = HeaderMap::new();
    h_bad.insert(RETRY_AFTER, HeaderValue::from_static("not-a-number"));
    assert_eq!(parse_retry_after_ms(&h_bad), None);

    // 无 Retry-After 时回落指数退避 1s / 2s / 4s。
    let fallback =
        ProviderError::Status { status: 429, body: "rate limit".to_owned(), retry_after_ms: None };
    assert_eq!(retry_delay_ms(1, &fallback), 1_000);
    assert_eq!(retry_delay_ms(2, &fallback), 2_000);
    assert_eq!(retry_delay_ms(3, &fallback), 4_000);
}
