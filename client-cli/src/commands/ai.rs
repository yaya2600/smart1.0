//! `red-cell-cli ai approvals`：本机审批库的人工决策入口。
//!
//! 这些命令不连接 teamserver，只读写审批库。审批库与 `red-cell-mcp`
//! 共用同一个文件（`RC_AI_APPROVAL_STORE`，默认在用户数据目录），
//! 因此 MCP 创建的待审批记录可以在这里查看、批准或拒绝。
//!
//! 安全约束：
//! - 只有人能调用这些命令，模型只能拿到批准后的一次性 token；
//! - `danger` 级操作必须用 `--confirm` 精确匹配记录里的 target；
//! - token 明文只在 `approve` 的响应里出现一次，不落盘、不写日志。

use std::path::Path;

use ai_core::approval::{
    Approval, ApprovalStore, DEFAULT_LIST_LIMIT, Decision, DecisionOutcome, MAX_LIST_LIMIT,
    format_rfc3339, now_unix, operator_from_env,
};
use ai_core::error::{ErrorCode, ToolError};
use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};

use crate::cli::{AiCommands, ApprovalCommands};
use crate::error::{CliError, EXIT_SUCCESS};
use crate::output::{OutputFormat, TextRender, TextRow, print_error, print_success};

// ── 常量 ─────────────────────────────────────────────────────────────────────

/// 审计里标识“决策来自 CLI”，与 MCP 的 `mcp` 区分。
const AUDIT_CLIENT: &str = "cli";

/// TTL 下限：0 会让 token 立即过期，CLI 直接拒绝这种输入。
const MIN_TTL_SECS: u64 = 1;

// ── 入口 ─────────────────────────────────────────────────────────────────────

/// 执行 `ai` 子命令。`store_path` / `operator` 来自 `ai` 的全局参数。
pub(crate) fn run(
    store_path: Option<&Path>,
    operator: Option<&str>,
    action: AiCommands,
    fmt: &OutputFormat,
) -> i32 {
    // `--store` 优先；否则按环境变量 / 用户数据目录解析，和 MCP 一致。
    let store = match store_path {
        Some(path) => ApprovalStore::new(path),
        None => match ApprovalStore::from_env() {
            Ok(store) => store,
            Err(error) => return fail(tool_error(error)),
        },
    };
    let operator = operator.map(str::to_owned).unwrap_or_else(operator_from_env);
    run_with_store(&store, &operator, action, fmt)
}

/// 用显式审批库与操作员执行；测试走这条路径，不读真实环境变量。
pub(crate) fn run_with_store(
    store: &ApprovalStore,
    operator: &str,
    action: AiCommands,
    fmt: &OutputFormat,
) -> i32 {
    let AiCommands::Approvals { action } = action;
    match action {
        ApprovalCommands::List { limit } => match list_output(store, limit) {
            Ok(output) => emit(fmt, &output),
            Err(error) => fail(error),
        },
        ApprovalCommands::Show { approval_id } => match show_output(store, &approval_id) {
            Ok(output) => emit(fmt, &output),
            Err(error) => fail(error),
        },
        ApprovalCommands::Approve { approval_id, ttl, confirm, reason } => {
            match approve_output(
                store,
                operator,
                &approval_id,
                ttl,
                confirm.as_deref(),
                reason.as_deref(),
            ) {
                Ok(output) => emit(fmt, &output),
                Err(error) => fail(error),
            }
        }
        ApprovalCommands::Deny { approval_id, reason } => {
            match deny_output(store, operator, &approval_id, &reason) {
                Ok(output) => emit(fmt, &output),
                Err(error) => fail(error),
            }
        }
    }
}

// ── 纯逻辑（便于单测，不写 stdout） ──────────────────────────────────────────

/// 列出审批记录。`limit` 的边界在这里统一校验。
fn list_output(
    store: &ApprovalStore,
    limit: Option<usize>,
) -> Result<ApprovalListOutput, CliError> {
    let limit = resolve_limit(limit)?;
    let records = store.list(limit).map_err(tool_error)?;
    Ok(ApprovalListOutput { store: store.path().display().to_string(), records })
}

/// 读取单条审批记录。
fn show_output(store: &ApprovalStore, approval_id: &str) -> Result<ApprovalOutput, CliError> {
    let approval = store.get(approval_id).map_err(tool_error)?;
    Ok(ApprovalOutput { store: store.path().display().to_string(), approval })
}

/// 批准一条记录。危险级别必须由 `confirm` 精确匹配 target。
fn approve_output(
    store: &ApprovalStore,
    operator: &str,
    approval_id: &str,
    ttl: Option<u64>,
    confirm: Option<&str>,
    reason: Option<&str>,
) -> Result<DecisionOutput, CliError> {
    if matches!(ttl, Some(value) if value < MIN_TTL_SECS) {
        return Err(CliError::InvalidArgs(format!("--ttl must be at least {MIN_TTL_SECS} second")));
    }
    let outcome = store
        .decide(approval_id, Decision::Approve, operator, confirm, ttl, reason, Some(AUDIT_CLIENT))
        .map_err(tool_error)?;
    Ok(DecisionOutput::new(store.path(), outcome))
}

/// 拒绝一条记录；原因由 `decide` 再校验一次，空字符串也会被拒绝。
fn deny_output(
    store: &ApprovalStore,
    operator: &str,
    approval_id: &str,
    reason: &str,
) -> Result<DecisionOutput, CliError> {
    let outcome = store
        .decide(approval_id, Decision::Deny, operator, None, None, Some(reason), Some(AUDIT_CLIENT))
        .map_err(tool_error)?;
    Ok(DecisionOutput::new(store.path(), outcome))
}

/// 校验列表条数：默认 50，范围 1-500。
fn resolve_limit(limit: Option<usize>) -> Result<usize, CliError> {
    match limit {
        None => Ok(DEFAULT_LIST_LIMIT),
        Some(0) => Err(CliError::InvalidArgs("--limit must be at least 1".to_owned())),
        Some(value) if value > MAX_LIST_LIMIT => {
            Err(CliError::InvalidArgs(format!("--limit must be at most {MAX_LIST_LIMIT}")))
        }
        Some(value) => Ok(value),
    }
}

// ── 错误映射与输出 ───────────────────────────────────────────────────────────

/// 把 `ai-core` 的工具错误映射成 CLI 错误。
///
/// 通用网络错误沿用既有退出码；审批类错误保留稳定错误码字符串，
/// 退出码统一为 1，脚本按 `error` 字段分支。
fn tool_error(error: ToolError) -> CliError {
    match error.code {
        ErrorCode::NotFound => CliError::NotFound(error.message),
        ErrorCode::AuthFailure => CliError::AuthFailure(error.message),
        ErrorCode::Unreachable => CliError::ServerUnreachable(error.message),
        ErrorCode::Timeout => CliError::Timeout(error.message),
        ErrorCode::RateLimited => {
            CliError::RateLimited { retry_after_secs: error.retry_after_secs }
        }
        ErrorCode::InvalidArgs => CliError::InvalidArgs(error.message),
        ErrorCode::ServerError => CliError::ServerError(error.message),
        code => CliError::AiTool { code: code.as_str(), message: error.message },
    }
}

/// 打印错误信封并返回退出码。
fn fail(error: CliError) -> i32 {
    print_error(&error).ok();
    error.exit_code()
}

/// 打印成功信封并返回退出码。
fn emit<T: Serialize + TextRender>(fmt: &OutputFormat, payload: &T) -> i32 {
    match print_success(fmt, payload) {
        Ok(()) => EXIT_SUCCESS,
        Err(error) => fail(error),
    }
}

// ── 输出类型 ─────────────────────────────────────────────────────────────────

/// `ai approvals list` 的输出。
#[derive(Debug)]
struct ApprovalListOutput {
    /// 审批库路径，方便确认读的是哪一份文件。
    store: String,
    /// 审批记录，已按创建时间倒序。
    records: Vec<Approval>,
}

impl Serialize for ApprovalListOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("store", &self.store)?;
        map.serialize_entry("total", &self.records.len())?;
        // 只暴露 public_json：consent token 摘要绝不出现在 CLI 输出里。
        let items: Vec<_> = self.records.iter().map(Approval::public_json).collect();
        map.serialize_entry("items", &items)?;
        map.end()
    }
}

impl TextRender for ApprovalListOutput {
    fn render_text(&self) -> String {
        let rows: Vec<ApprovalRow> = self.records.iter().map(ApprovalRow::from_approval).collect();
        format!("Store: {}\n{}", self.store, <Vec<ApprovalRow> as TextRender>::render_text(&rows))
    }
}

/// `ai approvals show` 的输出。
#[derive(Debug)]
struct ApprovalOutput {
    /// 审批库路径。
    store: String,
    /// 单条审批记录。
    approval: Approval,
}

impl Serialize for ApprovalOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("store", &self.store)?;
        map.serialize_entry("approval", &self.approval.public_json())?;
        map.end()
    }
}

impl TextRender for ApprovalOutput {
    fn render_text(&self) -> String {
        format!("Store: {}\n{}", self.store, approval_text(&self.approval))
    }
}

/// `ai approvals approve|deny` 的输出。
struct DecisionOutput {
    /// 审批库路径。
    store: String,
    /// 决策后的审批记录。
    approval: Approval,
    /// 一次性 token，只有批准时存在，只打印这一次。
    consent_token: Option<String>,
}

/// 手写 Debug：即使测试断言失败打印 `Ok` 值，也不会把 token 明文带进日志。
impl std::fmt::Debug for DecisionOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionOutput")
            .field("store", &self.store)
            .field("approval", &self.approval)
            .field("consent_token", &self.consent_token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl DecisionOutput {
    /// 从审批库返回值构造；token 原样带出，不做任何落盘。
    fn new(store_path: &Path, outcome: DecisionOutcome) -> Self {
        Self {
            store: store_path.display().to_string(),
            approval: outcome.approval,
            consent_token: outcome.consent_token,
        }
    }
}

impl Serialize for DecisionOutput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("store", &self.store)?;
        map.serialize_entry("approval", &self.approval.public_json())?;
        if let Some(token) = &self.consent_token {
            map.serialize_entry("consent_token", token)?;
        }
        map.end()
    }
}

impl TextRender for DecisionOutput {
    fn render_text(&self) -> String {
        let mut text = approval_text(&self.approval);
        if let Some(token) = &self.consent_token {
            text.push_str(&format!(
                "\n\n  consent_token (shown once): {token}\n\n\
                 Pass it back as the \"consent_token\" argument when retrying the tool."
            ));
        }
        format!("Store: {}\n{text}", self.store)
    }
}

/// 文本模式下的审批列表行。
struct ApprovalRow {
    /// 审批 ID。
    approval_id: String,
    /// 状态字符串。
    status: String,
    /// 工具名。
    tool: String,
    /// 风险级别。
    risk: String,
    /// 操作员。
    operator: String,
    /// 目标标识；没有时为空。
    target: String,
    /// 创建时间（RFC3339）。
    created: String,
    /// 过期时间；终态显示 `-`。
    expires: String,
}

impl ApprovalRow {
    /// 从审批记录构造，状态按当前时间推导。
    fn from_approval(record: &Approval) -> Self {
        let effective = record.effective(now_unix());
        Self {
            approval_id: effective.approval_id.clone(),
            status: effective.status.as_str().to_owned(),
            tool: effective.tool.clone(),
            risk: effective.risk.as_str().to_owned(),
            operator: effective.operator.clone(),
            target: effective.target.clone().unwrap_or_default(),
            created: format_rfc3339(effective.created_unix),
            expires: if effective.status.is_terminal() {
                "-".to_owned()
            } else {
                format_rfc3339(effective.expires_unix)
            },
        }
    }
}

impl TextRow for ApprovalRow {
    fn headers() -> Vec<&'static str> {
        vec!["Approval ID", "Status", "Tool", "Risk", "Operator", "Target", "Created", "Expires"]
    }

    fn row(&self) -> Vec<String> {
        vec![
            self.approval_id.clone(),
            self.status.clone(),
            self.tool.clone(),
            self.risk.clone(),
            self.operator.clone(),
            self.target.clone(),
            self.created.clone(),
            self.expires.clone(),
        ]
    }
}

/// 把一条审批记录渲染成多行文本；不含 token 摘要。
fn approval_text(record: &Approval) -> String {
    let effective = record.effective(now_unix());
    let mut lines = vec![
        format!("Approval {}", effective.approval_id),
        format!("  tool:        {}", effective.tool),
        format!("  risk:        {}", effective.risk.as_str()),
        format!("  status:      {}", effective.status.as_str()),
        format!("  operator:    {}", effective.operator),
        format!("  session_id:  {}", effective.session_id),
        format!("  args_sha256: {}", effective.args_sha256),
        format!("  summary:     {}", effective.summary),
        format!("  created:     {}", format_rfc3339(effective.created_unix)),
    ];
    if let Some(agent_id) = &effective.agent_id {
        lines.push(format!("  agent_id:    {agent_id}"));
    }
    if let Some(target) = &effective.target {
        lines.push(format!("  target:      {target}"));
    }
    if !effective.status.is_terminal() {
        lines.push(format!("  expires:     {}", format_rfc3339(effective.expires_unix)));
    }
    if let Some(decided) = effective.decided_unix {
        lines.push(format!("  decided:     {}", format_rfc3339(decided)));
    }
    if let Some(used) = effective.used_unix {
        lines.push(format!("  used:        {}", format_rfc3339(used)));
    }
    if let Some(reason) = &effective.reason {
        lines.push(format!("  reason:      {reason}"));
    }
    lines.push(format!(
        "  args:        {}",
        serde_json::to_string(&effective.args).unwrap_or_else(|_| "{}".to_owned())
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use ai_core::approval::{NewApproval, args_sha256};
    use ai_core::policy::RiskLevel;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    /// 测试固定操作员，避免依赖宿主机用户名。
    const TEST_OPERATOR: &str = "test-operator";

    /// 审批库 + 临时目录，目录必须活得比 store 久。
    struct Fixture {
        store: ApprovalStore,
        _dir: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let store = ApprovalStore::new(dir.path().join("approvals.jsonl"));
            Self { store, _dir: dir }
        }

        fn seed(&self, risk: RiskLevel, target: Option<&str>, ttl: Option<u64>) -> Approval {
            self.store
                .create(NewApproval {
                    tool: "agent_exec",
                    risk,
                    args: json!({"agent_id": "abc123", "command": "whoami"})
                        .as_object()
                        .cloned()
                        .expect("object"),
                    summary: "run whoami on abc123".to_owned(),
                    agent_id: Some("abc123".to_owned()),
                    target: target.map(str::to_owned),
                    operator: TEST_OPERATOR,
                    session_id: "session-1",
                    ttl_secs: ttl,
                    client: Some("test"),
                })
                .expect("create approval")
        }
    }

    fn to_json<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).expect("serialize output")
    }

    #[test]
    fn resolve_limit_enforces_bounds() {
        assert_eq!(resolve_limit(None).expect("default"), DEFAULT_LIST_LIMIT);
        assert_eq!(resolve_limit(Some(1)).expect("minimum"), 1);
        assert_eq!(resolve_limit(Some(MAX_LIST_LIMIT)).expect("maximum"), MAX_LIST_LIMIT);
        assert!(matches!(resolve_limit(Some(0)), Err(CliError::InvalidArgs(_))));
        assert!(matches!(resolve_limit(Some(MAX_LIST_LIMIT + 1)), Err(CliError::InvalidArgs(_))));
    }

    #[test]
    fn list_output_is_newest_first_and_hides_consent_hash() {
        let fixture = Fixture::new();
        let first = fixture.seed(RiskLevel::Confirm, None, None);
        // 创建时间精确到秒；跨一秒再建第二条，排序断言才稳定。
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = fixture.seed(RiskLevel::Confirm, None, None);

        let output = list_output(&fixture.store, Some(10)).expect("list");
        let json = to_json(&output);
        assert_eq!(json["total"], 2);
        assert_eq!(json["items"][0]["approval_id"], second.approval_id);
        assert_eq!(json["items"][1]["approval_id"], first.approval_id);
        // public_json 不包含 token 摘要字段。
        assert!(json["items"][0].get("consent_sha256").is_none());
        assert!(json["items"][0].get("consent_token").is_none());
    }

    #[test]
    fn show_output_reports_missing_approval_as_not_found() {
        let fixture = Fixture::new();
        let error = show_output(&fixture.store, "does-not-exist").expect_err("must fail");
        assert!(matches!(error, CliError::NotFound(_)));
        assert_eq!(error.exit_code(), crate::error::EXIT_NOT_FOUND);
    }

    #[test]
    fn approve_normal_risk_returns_token_exactly_once_in_json() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Confirm, None, None);

        let output = approve_output(
            &fixture.store,
            TEST_OPERATOR,
            &approval.approval_id,
            Some(120),
            None,
            Some("looks fine"),
        )
        .expect("approve");
        let token = output.consent_token.clone().expect("token issued");
        assert!(token.len() >= 32, "token must be high-entropy");

        let json = to_json(&output);
        assert_eq!(json["approval"]["status"], "approved");
        assert_eq!(json["consent_token"], token);
        // 摘要仍在库里，但不会出现在输出里。
        assert!(json["approval"].get("consent_sha256").is_none());

        // 同一审批不能再次决策；token 只发一次。
        let again = approve_output(
            &fixture.store,
            TEST_OPERATOR,
            &approval.approval_id,
            Some(120),
            None,
            None,
        )
        .expect_err("second approve must fail");
        assert!(matches!(again, CliError::AiTool { code: "APPROVAL_DENIED", .. }));
        // 审批记录的参数哈希仍可用于模型重试时的绑定校验。
        assert_eq!(
            approval.args_sha256,
            args_sha256(
                json!({"agent_id": "abc123", "command": "whoami"}).as_object().expect("object")
            )
        );
    }

    #[test]
    fn approve_danger_requires_exact_target_confirmation() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Danger, Some("abc123"), None);

        let missing =
            approve_output(&fixture.store, TEST_OPERATOR, &approval.approval_id, None, None, None)
                .expect_err("missing confirm must fail");
        assert!(matches!(missing, CliError::AiTool { code: "POLICY_DENIED", .. }));

        let wrong = approve_output(
            &fixture.store,
            TEST_OPERATOR,
            &approval.approval_id,
            None,
            Some("abc124"),
            None,
        )
        .expect_err("wrong confirm must fail");
        assert!(matches!(wrong, CliError::AiTool { code: "POLICY_DENIED", .. }));

        // 失败不改变状态：仍然可以带正确 target 批准。
        let output = approve_output(
            &fixture.store,
            TEST_OPERATOR,
            &approval.approval_id,
            None,
            Some("abc123"),
            None,
        )
        .expect("approve with exact target");
        assert!(output.consent_token.is_some());
    }

    #[test]
    fn deny_requires_reason_and_marks_record_denied() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Confirm, None, None);

        let blank = deny_output(&fixture.store, TEST_OPERATOR, &approval.approval_id, "   ")
            .expect_err("blank reason must fail");
        assert!(matches!(blank, CliError::InvalidArgs(_)));

        let output =
            deny_output(&fixture.store, TEST_OPERATOR, &approval.approval_id, "wrong target")
                .expect("deny");
        assert!(output.consent_token.is_none());
        let json = to_json(&output);
        assert_eq!(json["approval"]["status"], "denied");
        assert_eq!(json["approval"]["reason"], "wrong target");
        assert!(json.get("consent_token").is_none());
    }

    #[test]
    fn expired_approval_cannot_be_decided() {
        let fixture = Fixture::new();
        // TTL 0 表示立即过期，用于构造过期记录。
        let approval = fixture.seed(RiskLevel::Confirm, None, Some(0));
        let error =
            approve_output(&fixture.store, TEST_OPERATOR, &approval.approval_id, None, None, None)
                .expect_err("expired must fail");
        assert!(matches!(error, CliError::AiTool { code: "APPROVAL_EXPIRED", .. }));
    }

    #[test]
    fn operator_mismatch_is_rejected() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Confirm, None, None);
        let error =
            approve_output(&fixture.store, "someone-else", &approval.approval_id, None, None, None)
                .expect_err("operator mismatch must fail");
        assert!(matches!(error, CliError::AiTool { code: "APPROVAL_DENIED", .. }));
    }

    #[test]
    fn approve_rejects_zero_ttl_before_touching_the_store() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Confirm, None, None);
        let error = approve_output(
            &fixture.store,
            TEST_OPERATOR,
            &approval.approval_id,
            Some(0),
            None,
            None,
        )
        .expect_err("zero ttl must fail");
        assert!(matches!(error, CliError::InvalidArgs(_)));
        // 记录仍是 pending，没有被误改。
        assert_eq!(
            fixture.store.get(&approval.approval_id).expect("get").status,
            ai_core::approval::ApprovalStatus::Pending
        );
    }

    #[test]
    fn text_render_includes_token_only_for_approve() {
        let fixture = Fixture::new();
        let approval = fixture.seed(RiskLevel::Confirm, None, None);
        let output =
            approve_output(&fixture.store, TEST_OPERATOR, &approval.approval_id, None, None, None)
                .expect("approve");
        let rendered = output.render_text();
        assert!(rendered.contains("consent_token (shown once)"));
        assert!(rendered.contains("Store:"));
    }
}
