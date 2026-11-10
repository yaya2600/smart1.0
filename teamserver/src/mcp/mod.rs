//! `/mcp`：Model Context Protocol 服务端。
//!
//! 传输层用 Streamable HTTP：客户端向 `POST /mcp` 发送 JSON-RPC 2.0 消息，
//! 服务端对请求回 `application/json`，对通知回 `202 Accepted`。这里不保存
//! 会话状态（不签发 `Mcp-Session-Id`），因为工具调用本身无状态，AI 任务的
//! 进度由 `run_id` 关联。
//!
//! 鉴权直接复用 `/api/v1` 的中间件：`x-api-key`、`Authorization: Bearer`
//! 或 `x-session-token` 任选其一。这样 MCP 调用与普通 REST 调用共用同一套
//! RBAC、限流和审计，不产生第二套写入路径。

mod protocol;
mod surface;

use std::net::SocketAddr;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tracing::debug;

use crate::api::ApiIdentity;
use crate::api::ApiRuntime;
use crate::api::auth::api_auth_middleware;
use crate::api::session::SessionCredential;
use crate::app::TeamserverState;
use protocol::{JsonRpcRequest, RpcFailure, error_code, failure, success};

/// MCP 端点路径。
pub const MCP_PATH: &str = "/mcp";

/// 服务端首选的 MCP 协议版本。
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// 兼容的协议版本；客户端请求其中任一版本都原样回显。
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// 出现在 `serverInfo` 里的服务名。
const SERVER_NAME: &str = "red-cell";

/// 普通 JSON-RPC 请求体上限：1 MiB。
///
/// 正常调用（tools/list、tools/call、resources/read）都是小对象；
/// 1 MiB 足够容纳长命令与截图列表，还能挡住把 `/mcp` 当文件上传通道的用法。
const MAX_MCP_RPC_BYTES: usize = 1024 * 1024;

/// 硬上限：8 MiB。
///
/// 只有 `file_transfer` 的 `content_base64` 需要超过普通上限（约 6 MiB 原文），
/// 大文件应改用 `local_path` 由 teamserver 自己读盘，不必经 JSON 传输。
/// 相比原来的 64 MiB，单个请求的内存放大降到 1/8。
const MAX_MCP_BODY_BYTES: usize = 8 * 1024 * 1024;

/// `tools/call` 的方法名。
const METHOD_TOOLS_CALL: &str = "tools/call";

/// 给模型看的服务端说明。
const SERVER_INSTRUCTIONS: &str = "Red Cell teamserver。工具：agent_exec（在 agent 上执行命令/脚本，command=screenshot 抓屏）、file_transfer（上传/下载文件）、run_task（把自然语言任务交给内置 AI，涉及删除等危险动作时会返回 pending.token，需要再次 confirm）。agent 列表见资源 agents://list。";

/// 构造 `/mcp` 路由。
///
/// `api` 同时作为鉴权中间件的状态：`/mcp` 与 `/api/v1` 共用同一份密钥表、
/// 限流窗口和 AI 运行时。
pub fn mcp_routes(api: ApiRuntime) -> Router<TeamserverState> {
    Router::new()
        .route(MCP_PATH, post(handle_mcp).get(handle_get))
        .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
        .route_layer(middleware::from_fn_with_state(api, api_auth_middleware))
}

/// 该请求是否属于允许更大请求体的工具调用。
///
/// 只放行 `tools/call` 且 `params.name` 为 `file_transfer` 的请求；
/// 其余方法哪怕体积略大也一律按普通 RPC 限制处理。
fn allows_large_body(request: &JsonRpcRequest) -> bool {
    request.method == METHOD_TOOLS_CALL
        && request.params.get("name").and_then(Value::as_str)
            == Some(crate::ai::tools::TOOL_FILE_TRANSFER)
}

/// `GET /mcp`：本服务不提供服务端主动推送流，明确回 405。
async fn handle_get() -> Response {
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

/// `POST /mcp`：解析一条 JSON-RPC 消息并回包。
async fn handle_mcp(
    State(state): State<TeamserverState>,
    Extension(identity): Extension<ApiIdentity>,
    credential: Option<Extension<SessionCredential>>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return json_rpc_response(failure(
                Value::Null,
                error_code::PARSE_ERROR,
                format!("JSON 解析失败：{error}"),
            ));
        }
    };

    // MCP 2025-06-18 已移除批量请求；收到数组时明确拒绝，避免客户端误以为
    // 服务端支持却拿不到逐条结果。
    if parsed.is_array() {
        return json_rpc_response(failure(
            Value::Null,
            error_code::INVALID_REQUEST,
            "不支持 JSON-RPC 批量请求",
        ));
    }

    let request: JsonRpcRequest = match serde_json::from_value(parsed) {
        Ok(request) => request,
        Err(error) => {
            return json_rpc_response(failure(
                Value::Null,
                error_code::INVALID_REQUEST,
                format!("请求结构不合法：{error}"),
            ));
        }
    };

    // 体积分级：普通 RPC 只允许 1 MiB；超过就必须是 file_transfer 的调用，
    // 否则直接把「大请求体」这条内存放大路径关掉。
    if body.len() > MAX_MCP_RPC_BYTES && !allows_large_body(&request) {
        return json_rpc_response(failure(
            request.id.clone().unwrap_or(Value::Null),
            error_code::INVALID_PARAMS,
            format!(
                "请求体 {} 字节超过普通 RPC 上限 {} 字节；只有 file_transfer 允许到 {} 字节",
                body.len(),
                MAX_MCP_RPC_BYTES,
                MAX_MCP_BODY_BYTES
            ),
        ));
    }

    if request.jsonrpc != "2.0" {
        return json_rpc_response(failure(
            request.id.unwrap_or(Value::Null),
            error_code::INVALID_REQUEST,
            "jsonrpc 必须是 \"2.0\"",
        ));
    }

    // 通知没有 id：执行完不回包。当前通知（initialized、cancelled）不需要
    // 服务端副作用，记录一条日志即可。
    if request.id.is_none() {
        debug!(method = %request.method, "收到 MCP 通知");
        return StatusCode::ACCEPTED.into_response();
    }

    let id = request.id.clone().unwrap_or(Value::Null);
    let client_ip = connect_info
        .map_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)), |Extension(ConnectInfo(addr))| addr);
    // 中间件成功时一定注入凭据；缺失属于内部装配错误。
    let Some(Extension(credential)) = credential else {
        return json_rpc_response(failure(
            id,
            error_code::INTERNAL_ERROR,
            "缺少调用凭据，无法转发内部请求",
        ));
    };

    match dispatch(&state, &identity, &credential, client_ip, &request).await {
        Ok(result) => json_rpc_response(success(id, result)),
        Err(error) => json_rpc_response(failure(id, error.code, error.message)),
    }
}

/// 方法分发。
async fn dispatch(
    state: &TeamserverState,
    identity: &ApiIdentity,
    credential: &SessionCredential,
    client_ip: SocketAddr,
    request: &JsonRpcRequest,
) -> Result<Value, RpcFailure> {
    // 外部 MCP 工具表随 profile 的 Ai.McpServers 配置走；
    // 未配置 AI 时为空表，工具面与旧版完全一致。
    let mcp_servers = state.profile.ai.as_ref().map(|ai| ai.mcp_servers.as_slice()).unwrap_or(&[]);

    match request.method.as_str() {
        "initialize" => Ok(initialize_result(&request.params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": surface::tool_definitions(mcp_servers).await })),
        "tools/call" => {
            surface::call_tool(state, client_ip, identity, credential, &request.params, mcp_servers)
                .await
        }
        "resources/list" => Ok(surface::resource_list()),
        "resources/templates/list" => Ok(surface::resource_templates()),
        "resources/read" => {
            surface::read_resource(state, identity, client_ip, credential, &request.params).await
        }
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "logging/setLevel" => Ok(json!({})),
        other => Err(RpcFailure::new(error_code::METHOD_NOT_FOUND, format!("方法不存在：{other}"))),
    }
}

/// 处理 `initialize`，回显客户端支持的协议版本。
fn initialize_result(params: &Value) -> Value {
    let requested =
        params.get("protocolVersion").and_then(Value::as_str).unwrap_or(MCP_PROTOCOL_VERSION);
    let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        MCP_PROTOCOL_VERSION
    };

    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": false },
            "resources": { "subscribe": false, "listChanged": false },
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": SERVER_INSTRUCTIONS,
    })
}

/// 统一按 `application/json` 回包。
fn json_rpc_response(payload: Value) -> Response {
    (StatusCode::OK, Json(payload)).into_response()
}

#[cfg(test)]
mod tests {
    use super::{JsonRpcRequest, METHOD_TOOLS_CALL, allows_large_body};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::api::auth::API_KEY_HEADER;
    use crate::app::{build_router, build_test_state};

    /// 发一条 JSON-RPC 请求，返回 HTTP 状态与响应体。
    async fn rpc(method: &str, params: Value) -> (StatusCode, Value) {
        let app = build_router(build_test_state().await);
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header(API_KEY_HEADER, "test-key")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.expect("body");
        let value = serde_json::from_slice(&bytes).expect("json body");
        (status, value)
    }

    /// 工具面必须正好是 3 个：多一个都算回归。
    #[tokio::test]
    async fn tools_list_exposes_three_tools() {
        let (status, body) = rpc("tools/list", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let tools = body["result"]["tools"].as_array().expect("tools 数组");
        let names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(names, vec!["agent_exec", "file_transfer", "run_task"]);
    }

    /// `initialize` 必须回显客户端协议版本并声明 tools/resources 能力。
    #[tokio::test]
    async fn initialize_echoes_protocol_version() {
        let (status, body) =
            rpc("initialize", serde_json::json!({ "protocolVersion": "2025-03-26" })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(body["result"]["serverInfo"]["name"], "red-cell");
        assert!(body["result"]["capabilities"]["tools"].is_object());
        assert!(body["result"]["capabilities"]["resources"].is_object());
    }

    /// 资源面：一个固定资源 + 一个模板。
    #[tokio::test]
    async fn resources_are_listed() {
        let (_, body) = rpc("resources/list", serde_json::json!({})).await;
        assert_eq!(body["result"]["resources"][0]["uri"], "agents://list");

        let (_, templates) = rpc("resources/templates/list", serde_json::json!({})).await;
        assert_eq!(templates["result"]["resourceTemplates"][0]["uriTemplate"], "ai://runs/{runId}");
    }

    /// 未配置 AI 时 `run_task` 必须给出 `isError: true`，而不是协议错误。
    #[tokio::test]
    async fn run_task_reports_disabled_as_tool_error() {
        let (status, body) = rpc(
            "tools/call",
            serde_json::json!({
                "name": "run_task",
                "arguments": { "action": "start", "instruction": "列出所有 agent" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], true);
        let text = body["result"]["content"][0]["text"].as_str().expect("text 内容");
        assert!(text.contains("AI_DISABLED"), "实际文本：{text}");
    }

    /// 通知（没有 `id`）不回包，按 Streamable HTTP 约定回 202。
    #[tokio::test]
    async fn notification_returns_accepted() {
        let app = build_router(build_test_state().await);
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header(API_KEY_HEADER, "test-key")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::ACCEPTED);
    }

    /// 本服务不做服务端推送，`GET /mcp` 明确回 405。
    #[tokio::test]
    async fn get_is_method_not_allowed() {
        let app = build_router(build_test_state().await);
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/mcp")
                    .header(API_KEY_HEADER, "test-key")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    /// 未知方法必须回 -32601。
    #[tokio::test]
    async fn unknown_method_is_method_not_found() {
        let (status, body) = rpc("does/not/exist", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["error"]["code"], -32601);
    }

    /// 构造一条 `tools/call` 请求。
    fn call(tool: &str) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: Some(serde_json::json!(1)),
            method: METHOD_TOOLS_CALL.to_owned(),
            params: serde_json::json!({ "name": tool, "arguments": {} }),
        }
    }

    /// `file_transfer` 允许超过普通 RPC 上限，走 8 MiB 硬上限。
    #[test]
    fn file_transfer_may_exceed_normal_limit() {
        assert!(allows_large_body(&call(crate::ai::tools::TOOL_FILE_TRANSFER)));
    }

    /// 其余工具仍受 1 MiB 普通上限约束。
    #[test]
    fn other_tools_stay_under_normal_limit() {
        assert!(!allows_large_body(&call("agent_exec")));
        assert!(!allows_large_body(&call("run_task")));
    }

    /// 非 `tools/call` 方法即使参数里带 file_transfer 也不放行。
    #[test]
    fn non_tool_call_methods_are_limited() {
        let request = JsonRpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: Some(serde_json::json!(1)),
            method: "resources/read".to_owned(),
            params: serde_json::json!({ "name": crate::ai::tools::TOOL_FILE_TRANSFER }),
        };
        assert!(!allows_large_body(&request));
    }
}
