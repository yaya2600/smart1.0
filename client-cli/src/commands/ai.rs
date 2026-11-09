//! `red-cell-cli ai` — operate the teamserver's built-in AI runtime.
//!
//! # Subcommands
//!
//! | Command | API call | Notes |
//! |---|---|---|
//! | `ai status` | `GET /ai/status` | providers, default provider, model catalog |
//! | `ai run <instruction>` | `POST /ai/runs` | starts a background run |
//! | `ai show <run-id>` | `GET /ai/runs/{id}` | snapshot + events (`--after` for增量) |
//! | `ai confirm <run-id> --token` | `POST /ai/runs/{id}/confirm` | single-use consent token |
//! | `ai cancel <run-id>` | `POST /ai/runs/{id}/cancel` | stops the run |
//! | `ai deny <run-id>` | `POST /ai/runs/{id}/deny` | rejects the pending batch (`confirm_denied`) |
//! | `ai approvals` | `GET /ai/pending` | every pending batch owned by this operator |
//!
//! The teamserver owns the model loop.  This module never prompts: every
//! input arrives as a flag, so the command is safe for agent-driven loops.

use serde::Serialize;
use serde_json::json;

use crate::AiCommands;
use crate::client::ApiClient;
use crate::error::{CliError, EXIT_SUCCESS};
use crate::output::{OutputFormat, TextRender, print_error, print_success};

/// 允许的确认范围：只批准当前批次，或本次 run 内同类动作不再询问。
const CONFIRM_SCOPES: &[&str] = &["once", "run"];

/// 把服务端返回的任意 JSON 包成可打印类型。
#[derive(Debug, Serialize)]
pub(crate) struct AiPayload(pub serde_json::Value);

impl TextRender for AiPayload {
    fn render_text(&self) -> String {
        // text 模式直接美化输出；失败时退回紧凑格式，避免因格式化丢结果。
        serde_json::to_string_pretty(&self.0)
            .or_else(|_| serde_json::to_string(&self.0))
            .unwrap_or_default()
    }
}

/// run ID 只允许安全字符，避免拼出意外路径。
fn validate_run_id(run_id: &str) -> Result<(), CliError> {
    if run_id.is_empty() {
        return Err(CliError::InvalidArgs("run-id 不能为空".to_owned()));
    }
    if !run_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err(CliError::InvalidArgs(format!(
            "非法 run-id '{run_id}'：只允许字母、数字、'-'、'_'、'.'"
        )));
    }
    Ok(())
}

fn emit(payload: serde_json::Value, fmt: &OutputFormat) -> i32 {
    match print_success(fmt, &AiPayload(payload)) {
        Ok(()) => EXIT_SUCCESS,
        Err(e) => {
            print_error(&e).ok();
            e.exit_code()
        }
    }
}

fn report(err: CliError) -> i32 {
    print_error(&err).ok();
    err.exit_code()
}

/// Dispatch an [`AiCommands`] variant and return a process exit code.
pub async fn run(client: &ApiClient, fmt: &OutputFormat, action: AiCommands) -> i32 {
    match action {
        AiCommands::Status => match client.get::<serde_json::Value>("/ai/status").await {
            Ok(value) => emit(value, fmt),
            Err(e) => report(e),
        },

        AiCommands::Run { instruction, session, provider, model } => {
            if instruction.trim().is_empty() {
                return report(CliError::InvalidArgs("instruction 不能为空".to_owned()));
            }
            let body = json!({
                "instruction": instruction,
                "session_id": session,
                "provider": provider,
                "model": model,
            });
            match client.post::<_, serde_json::Value>("/ai/runs", &body).await {
                Ok(value) => emit(value, fmt),
                Err(e) => report(e),
            }
        }

        AiCommands::Show { run_id, after } => {
            if let Err(e) = validate_run_id(&run_id) {
                return report(e);
            }
            let path = match after {
                Some(seq) => format!("/ai/runs/{run_id}?after={seq}"),
                None => format!("/ai/runs/{run_id}"),
            };
            match client.get::<serde_json::Value>(&path).await {
                Ok(value) => emit(value, fmt),
                Err(e) => report(e),
            }
        }

        AiCommands::Confirm { run_id, token, scope } => {
            if let Err(e) = validate_run_id(&run_id) {
                return report(e);
            }
            if !CONFIRM_SCOPES.contains(&scope.as_str()) {
                return report(CliError::InvalidArgs(format!(
                    "未知 scope '{scope}'：只支持 once 或 run"
                )));
            }
            if token.trim().is_empty() {
                return report(CliError::InvalidArgs("token 不能为空".to_owned()));
            }
            let body = json!({ "token": token, "scope": scope });
            match client
                .post::<_, serde_json::Value>(&format!("/ai/runs/{run_id}/confirm"), &body)
                .await
            {
                Ok(value) => emit(value, fmt),
                Err(e) => report(e),
            }
        }

        AiCommands::Cancel { run_id } => {
            if let Err(e) = validate_run_id(&run_id) {
                return report(e);
            }
            match client.post_empty::<serde_json::Value>(&format!("/ai/runs/{run_id}/cancel")).await
            {
                Ok(value) => emit(value, fmt),
                Err(e) => report(e),
            }
        }

        AiCommands::Deny { run_id } => {
            if let Err(e) = validate_run_id(&run_id) {
                return report(e);
            }
            match client.post_empty::<serde_json::Value>(&format!("/ai/runs/{run_id}/deny")).await {
                Ok(value) => emit(value, fmt),
                Err(e) => report(e),
            }
        }

        AiCommands::Approvals => match client.get::<serde_json::Value>("/ai/pending").await {
            Ok(value) => emit(value, fmt),
            Err(e) => report(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{CONFIRM_SCOPES, validate_run_id};

    #[test]
    fn run_id_accepts_expected_shapes() {
        assert!(validate_run_id("run-123").is_ok());
        assert!(validate_run_id("abc_DEF.1").is_ok());
    }

    #[test]
    fn run_id_rejects_empty_and_path_separators() {
        assert!(validate_run_id("").is_err());
        assert!(validate_run_id("../etc").is_err());
        assert!(validate_run_id("run/123").is_err());
        assert!(validate_run_id("run 123").is_err());
    }

    #[test]
    fn confirm_scope_only_allows_once_or_run() {
        assert!(CONFIRM_SCOPES.contains(&"once"));
        assert!(CONFIRM_SCOPES.contains(&"run"));
        assert!(!CONFIRM_SCOPES.contains(&"always"));
    }
}
