//! SmartLink 内置 AI。
//!
//! 当前阶段（P0）只落地内部工具层：4 个工具全部通过进程内 REST 通道执行，
//! 与普通客户端共用同一套鉴权、RBAC 与审计。provider、run 状态机、`/mcp`
//! 端点按 `docs/AI-SIMPLE-PLAN.md` 的 P1-P3 继续叠加。

pub mod agent_loop;
pub mod chat_store;
pub mod confirm;
pub mod context_bridge;
pub mod kb;
pub mod knowledge;
pub mod memory;
pub mod provider;
pub mod results;
pub mod run;
pub mod run_store;
pub mod session;
pub mod skill;
pub mod state_machine;
pub mod stop_reason;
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
pub use memory::{
    MemoryEntry, MemoryKind, MemoryScope, MemorySource, MemoryStore, MemoryTrust,
    MemoryWriteOutcome, MergeHint, NewMemory,
};
pub use provider::{ProviderClient, ProviderConfig, ProviderError, ProviderKind};
pub use run::{
    AiProviderStatus, AiRunError, AiRuntime, AiStatusView, RunEvent, RunEventBody, RunSnapshot,
    StartRequestOptions, UsageSummary,
};
pub use run_store::{PendingRecord, RunEventRecord, RunRecord, RunStore};
pub use session::SessionApi;
pub use skill::{
    InvalidSkill, MAX_INJECTED_SKILLS, SkillListing, SkillMeta, SkillRegistry, SkillRisk,
    SkillSummary,
};
pub use state_machine::{RunStatus, TransitionError, transition};
pub use stop_reason::StopReason;
pub use types::{ToolContent, ToolDefinition, ToolError, ToolOutcome, content_to_json};
#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::tools::{
        TOOL_AGENT_EXEC, TOOL_AGENT_KILL, TOOL_FILE_TRANSFER, TOOL_KNOWLEDGE_SEARCH,
        TOOL_LISTENER_CONTROL, TOOL_MEMORY_SEARCH, TOOL_MEMORY_WRITE, TOOL_RESULT_READ,
        TOOL_SCREEN_READ, TOOL_TEAMSERVER_API, TOOL_WORKSPACE_EDIT, TOOL_WORKSPACE_READ,
        TOOL_WORKSPACE_SHELL, TOOL_WORKSPACE_WRITE,
    };
    use super::*;
    use crate::api::session::SessionCredential;
    use crate::{api_routes, app::build_test_state};
    use red_cell_common::config::OperatorRole;

    /// 单元测试统一用 admin 发起者，只验证工具自身行为，不验证角色门禁。
    fn admin_context() -> tools::ToolContext<'static> {
        tools::ToolContext::new("test-key", OperatorRole::Admin, 16 * 1024)
    }

    /// 内部工具面固定为 14 个：5 个团队工具 + 4 个本机工作区工具 + 1 个结果回读 +
    /// 1 个读屏 + 2 个长期记忆 + 1 个知识库检索。
    #[test]
    fn internal_tool_surface_is_fourteen() {
        let names: Vec<String> =
            tools::definitions().iter().map(|tool| tool.name.clone()).collect();
        assert_eq!(
            names,
            vec![
                TOOL_AGENT_EXEC.to_owned(),
                TOOL_FILE_TRANSFER.to_owned(),
                TOOL_AGENT_KILL.to_owned(),
                TOOL_LISTENER_CONTROL.to_owned(),
                TOOL_TEAMSERVER_API.to_owned(),
                TOOL_WORKSPACE_SHELL.to_owned(),
                TOOL_WORKSPACE_READ.to_owned(),
                TOOL_WORKSPACE_WRITE.to_owned(),
                TOOL_WORKSPACE_EDIT.to_owned(),
                TOOL_RESULT_READ.to_owned(),
                TOOL_SCREEN_READ.to_owned(),
                TOOL_MEMORY_SEARCH.to_owned(),
                TOOL_MEMORY_WRITE.to_owned(),
                TOOL_KNOWLEDGE_SEARCH.to_owned(),
            ]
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

        let error = tools::call(
            &api,
            &admin_context(),
            "definitely_not_a_tool",
            &serde_json::json!({}),
            &[],
        )
        .await
        .expect_err("未知工具应失败");
        assert_eq!(error.code, "INVALID_ARGS");
    }

    /// AI 权限不得超过发起者：非 admin 角色一律拿不到宿主机工具。
    #[tokio::test]
    async fn workspace_tools_require_admin_role() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );

        for role in [OperatorRole::Analyst, OperatorRole::Operator] {
            let context = tools::ToolContext::new("test-key", role, 16 * 1024);
            for name in [
                TOOL_WORKSPACE_SHELL.to_owned(),
                TOOL_WORKSPACE_READ.to_owned(),
                TOOL_WORKSPACE_WRITE.to_owned(),
                TOOL_WORKSPACE_EDIT.to_owned(),
            ] {
                let error = tools::call(&api, &context, &name, &serde_json::json!({}), &[])
                    .await
                    .expect_err("非 admin 角色不应拿到宿主机工具");
                assert_eq!(error.code, "PERMISSION_DENIED", "{role:?} 调用 {name}");
            }
        }
    }

    /// `file_transfer` 触碰本机文件时同样按宿主机能力限权：
    /// 低权限操作员不能用它把 teamserver 本机文件读走或写到任意路径。
    #[tokio::test]
    async fn file_transfer_with_local_path_requires_admin_role() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );
        let with_local = serde_json::json!({
            "direction": "upload",
            "agent": "DEADBEEF",
            "remote_path": "/tmp/x",
            "local_path": "/etc/passwd",
        });

        for role in [OperatorRole::Analyst, OperatorRole::Operator] {
            let context = tools::ToolContext::new("test-key", role, 16 * 1024);
            let error = tools::call(&api, &context, TOOL_FILE_TRANSFER, &with_local, &[])
                .await
                .expect_err("非 admin 角色不应读写本机文件");
            assert_eq!(error.code, "PERMISSION_DENIED", "{role:?} 带 local_path");
        }

        // 不带 local_path 的纯 base64 传输不因角色被拒；用不存在的 agent 触发后续失败，
        // 只要错误码不是 PERMISSION_DENIED，就说明已经越过角色门禁。
        let context = tools::ToolContext::new("test-key", OperatorRole::Operator, 16 * 1024);
        let error = tools::call(
            &api,
            &context,
            TOOL_FILE_TRANSFER,
            &serde_json::json!({
                "direction": "upload",
                "agent": "DEADBEEF",
                "remote_path": "/tmp/x",
                "content_base64": "aGk=",
            }),
            &[],
        )
        .await
        .expect_err("不存在的 agent 应失败");
        assert_ne!(error.code, "PERMISSION_DENIED");
    }

    /// 通用通道能透传查询命令。
    #[tokio::test]
    async fn teamserver_api_lists_agents() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );

        let outcome = tools::call(
            &api,
            &admin_context(),
            TOOL_TEAMSERVER_API,
            &serde_json::json!({"command": "agent.list"}),
            &[],
        )
        .await
        .expect("teamserver_api agent.list");

        assert_eq!(outcome.structured.get("command"), Some(&serde_json::json!("agent.list")));
        assert!(outcome.structured.get("result").is_some_and(serde_json::Value::is_array));
    }

    /// 白名单外命令与非对象参数都必须被拒绝，不能落到服务端。
    #[tokio::test]
    async fn teamserver_api_rejects_bad_command_and_args() {
        let state = build_test_state().await;
        let router =
            api_routes(state.api.clone().with_auth_service(state.auth.clone())).with_state(state);
        let api = SessionApi::new(
            router,
            SocketAddr::from(([127, 0, 0, 1], 40000)),
            SessionCredential::ApiKey("test-key".to_owned()),
        );

        let unknown = tools::call(
            &api,
            &admin_context(),
            TOOL_TEAMSERVER_API,
            &serde_json::json!({"command": "internal.secret"}),
            &[],
        )
        .await
        .expect_err("白名单外命令应失败");
        assert_eq!(unknown.code, "INVALID_ARGS");

        let bad_args = tools::call(
            &api,
            &admin_context(),
            TOOL_TEAMSERVER_API,
            &serde_json::json!({"command": "agent.list", "args": []}),
            &[],
        )
        .await
        .expect_err("args 必须是对象");
        assert_eq!(bad_args.code, "INVALID_ARGS");
    }
}
