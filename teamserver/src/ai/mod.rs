//! SmartLink 内置 AI。
//!
//! 当前阶段（P0）只落地内部工具层：4 个工具全部通过进程内 REST 通道执行，
//! 与普通客户端共用同一套鉴权、RBAC 与审计。provider、run 状态机、`/mcp`
//! 端点按 `docs/AI-SIMPLE-PLAN.md` 的 P1-P3 继续叠加。

pub mod agent_loop;
pub mod chat_store;
pub mod confirm;
pub mod knowledge;
pub mod provider;
pub mod run;
pub mod session;
pub mod tools;
pub mod types;

pub use agent_loop::{LoopError, run_loop};
pub use chat_store::{
    ChatSessionStore, MAX_PERSISTED_SESSIONS, MAX_SESSION_BYTES, MAX_SESSION_MESSAGES,
};
pub use confirm::{RiskAssessment, assess};
pub use knowledge::{
    DistillResult, KnowledgeEntry, KnowledgeKind, KnowledgeStore, MAX_INJECTED_KNOWLEDGE,
    NewKnowledge,
};
pub use provider::{ProviderClient, ProviderConfig, ProviderError, ProviderKind};
pub use run::{
    AiProviderStatus, AiRunError, AiRuntime, AiStatusView, RunEvent, RunEventBody, RunSnapshot,
    RunStatus,
};
pub use session::SessionApi;
pub use types::{ToolContent, ToolDefinition, ToolError, ToolOutcome, content_to_json};
#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::tools::{
        TOOL_AGENT_EXEC, TOOL_AGENT_KILL, TOOL_FILE_TRANSFER, TOOL_LISTENER_CONTROL,
    };
    use super::*;
    use crate::api::session::SessionCredential;
    use crate::{api_routes, app::build_test_state};

    /// 内部工具面固定为 4 个，防止后续实现悄悄加回只读工具。
    #[test]
    fn internal_tool_surface_is_four() {
        let names: Vec<&str> = tools::definitions().iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            vec![TOOL_AGENT_EXEC, TOOL_FILE_TRANSFER, TOOL_AGENT_KILL, TOOL_LISTENER_CONTROL]
        );
    }

    /// 进程内通道能带着测试 API key 通过真实中间件。
    #[tokio::test]
    async fn session_api_can_list_agents() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );

        let data = api.call("agent.list", &serde_json::json!({})).await.expect("agent.list");
        assert!(data.is_array(), "agent.list 应返回裸数组，实际 {data}");
    }

    /// 未知工具必须给出参数错误，而不是静默成功。
    #[tokio::test]
    async fn unknown_tool_is_rejected() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );

        let error = tools::call(&api, "definitely_not_a_tool", &serde_json::json!({}))
            .await
            .expect_err("未知工具应失败");
        assert_eq!(error.code, "INVALID_ARGS");
    }
}
