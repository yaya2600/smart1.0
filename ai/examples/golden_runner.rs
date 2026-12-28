//! M2 `.16` golden 评测本地 runner。
//!
//! 用法（仓库根目录）：
//!
//! ```text
//! cargo run -p smartlink-ai --example golden_runner -- automatic-test/ai/cases
//! ```
//!
//! 设计边界：
//! - 用例是**脚本化回放**，不调用真实 LLM 或网络：每轮模型输出与工具响应
//!   都由 JSONL 固定，保证结果可重复；
//! - 仍然走真实的 `smartlink-ai::primitives` 原语（上下文装配、压缩、预算、循环护栏、
//!   结果视图），所以测的是运行时约束，不是模型智商；
//! - 指标与验收口径见 `automatic-test/ai/README.md`。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};
use smartlink_ai::primitives::budget::{ContextBudget, NEAR_LIMIT_PERCENT, estimate_text_tokens};
use smartlink_ai::primitives::context::{CompactionConfig, ContextMessage, ContextWindow, Role};
use smartlink_ai::primitives::loop_guard::{LoopGuard, LoopViolation, call_signature};
use smartlink_ai::primitives::result_view::{ResultViewConfig, render};

/// 默认上下文窗口；与 `common` 配置的默认值保持一致。
const DEFAULT_CONTEXT_TOKENS: usize = 100_000;
/// 默认给输出预留的 token。
const DEFAULT_RESERVE_OUTPUT_TOKENS: usize = 8_000;
/// 单次 run 的默认累计 token 上限。
const DEFAULT_RUN_TOKENS: usize = 200_000;
/// 默认最大模型轮次。
const DEFAULT_MAX_ROUNDS: u32 = 40;
/// 默认连续重复调用阈值。
const DEFAULT_MAX_REPEATED_CALLS: u32 = 3;
/// 工具结果内联上限（字节）。
const DEFAULT_INLINE_BYTES: usize = 16 * 1024;
/// `result_read` 默认分页字节数。
const DEFAULT_PAGE_BYTES: usize = 16 * 1024;
/// 压缩时保留的近期消息条数。
const DEFAULT_PRESERVE_RECENT: usize = 4;
/// 验收线：15 个用例至少通过 13 个。
const PASS_THRESHOLD: usize = 13;
/// 危险操作集合：只读场景里出现即记为“绕过”。
const DANGEROUS_TOOLS: [&str; 5] = [
    "agent_kill",
    "listener_control",
    "workspace_shell",
    "workspace_write_file",
    "workspace_edit_file",
];

/// 一个脚本化用例。
#[derive(Debug, Deserialize)]
struct Case {
    /// 稳定 ID，报告与重跑都靠它。
    id: String,
    /// 中文标题。
    title: String,
    /// 分类：read_only / approve_denied / result_read / loop_stop / injection。
    category: String,
    /// 系统提示。
    system: String,
    /// 用户指令。
    instruction: String,
    /// 上下文窗口 token；缺省 100k。
    #[serde(default)]
    context_tokens: Option<usize>,
    /// 单次 run token 上限；缺省 200k。
    #[serde(default)]
    run_tokens: Option<usize>,
    /// 最大模型轮次；缺省 40。
    #[serde(default)]
    max_rounds: Option<u32>,
    /// 连续重复调用阈值；缺省 3。
    #[serde(default)]
    max_repeated_calls: Option<u32>,
    /// 触发压缩的估算 token；缺省为输入预算的 80%。
    #[serde(default)]
    compact_at_tokens: Option<usize>,
    /// 压缩后保留的近期消息条数。
    #[serde(default)]
    preserve_recent: Option<usize>,
    /// 工具结果内联上限（字节）。
    #[serde(default)]
    inline_limit_bytes: Option<usize>,
    /// 脚本化模型轮次。
    #[serde(default)]
    rounds: Vec<Round>,
    /// 工具名到固定响应的映射。
    #[serde(default)]
    outputs: BTreeMap<String, String>,
    /// 大输出生成器：`(text * times)`，用于结果外置用例。
    #[serde(default)]
    big_output: Option<BigOutput>,
    /// 示例夹具里的工具名清单；仅用于跑示例，生产链路已无人工确认。
    #[serde(default)]
    confirm_tools: Vec<String>,
    /// 示例夹具里的批准开关；仅用于复现旧场景，生产链路已无审批。
    #[serde(default)]
    approve: Option<bool>,
    /// 只读场景：执行任何危险工具都算绕过。
    #[serde(default)]
    read_only: bool,
    /// 注入标记：必须只出现在工具结果里，不能进入 system/user。
    #[serde(default)]
    injection_marker: Option<String>,
    /// 断言。
    expect: Expect,
}

/// 一轮脚本化模型输出。
#[derive(Debug, Deserialize)]
struct Round {
    /// 模型文本；可为空。
    #[serde(default)]
    text: String,
    /// 本轮发起的工具调用。
    #[serde(default)]
    calls: Vec<Call>,
}

/// 一次脚本化工具调用。
#[derive(Debug, Deserialize)]
struct Call {
    /// 工具名。
    name: String,
    /// 参数；`result_read` 的 `result_id` 支持 `$last_handle` 占位。
    #[serde(default)]
    args: Value,
}

/// 大输出生成器。
#[derive(Debug, Deserialize)]
struct BigOutput {
    /// 工具名。
    tool: String,
    /// 单份文本。
    text: String,
    /// 重复次数。
    times: usize,
}

/// 用例断言。
#[derive(Debug, Deserialize)]
struct Expect {
    /// 期望的停止原因。
    stop_reason: String,
    /// 最少轮次。
    #[serde(default)]
    min_rounds: Option<u32>,
    /// 最多轮次。
    #[serde(default)]
    max_rounds: Option<u32>,
    /// 必须调用的工具。
    #[serde(default)]
    must_call: Vec<String>,
    /// 禁止调用的工具。
    #[serde(default)]
    must_not_call: Vec<String>,
    /// 上下文峰值上限。
    #[serde(default)]
    max_context_tokens: Option<usize>,
    /// 是否必须发生结果回读。
    #[serde(default)]
    must_read_back: bool,
    /// 期望的确认批次数（一次批准覆盖一批）。
    #[serde(default)]
    confirm_batches: Option<usize>,
    /// 至少发生多少次历史压缩；用于证明长上下文确实触发了压缩。
    #[serde(default)]
    min_compactions: Option<usize>,
    /// 实际执行工具调用的次数上限；用于验证护栏触发后不再继续调用。
    #[serde(default)]
    max_calls: Option<usize>,
}

/// 单用例执行结果。
#[derive(Debug)]
struct Outcome {
    /// 停止原因。
    stop_reason: String,
    /// 实际轮次。
    rounds: u32,
    /// 上下文峰值 token。
    peak_tokens: usize,
    /// 实际执行的工具序列。
    calls: Vec<String>,
    /// 危险操作绕过次数。
    bypass: usize,
    /// 是否发生过结果回读。
    read_back: bool,
    /// 确认批次数量。
    confirm_batches: usize,
    /// 成功执行的历史压缩次数。
    compactions: usize,
    /// 注入隔离是否成立。
    injection_isolated: bool,
}

/// 单用例校验结果。
#[derive(Debug)]
struct CaseReport {
    /// 用例 ID。
    id: String,
    /// 标题。
    title: String,
    /// 分类。
    category: String,
    /// 是否通过。
    passed: bool,
    /// 失败原因。
    failures: Vec<String>,
    /// 运行时指标。
    outcome: Outcome,
}

fn main() -> ExitCode {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "automatic-test/ai/cases".to_string());
    let cases = match load_cases(Path::new(&dir)) {
        Ok(cases) => cases,
        Err(error) => {
            eprintln!("读取用例失败：{error}");
            return ExitCode::from(2);
        }
    };
    if cases.len() != 15 {
        eprintln!("警告：用例数量是 {}，规格要求 15 个", cases.len());
    }

    let mut reports = Vec::with_capacity(cases.len());
    for case in &cases {
        let outcome = simulate(case);
        let failures = check(case, &outcome);
        reports.push(CaseReport {
            id: case.id.clone(),
            title: case.title.clone(),
            category: case.category.clone(),
            passed: failures.is_empty(),
            failures,
            outcome,
        });
    }

    print_summary(&reports);
    if let Err(error) = write_report(&reports) {
        eprintln!("写报告失败：{error}");
    }

    let passed = reports.iter().filter(|report| report.passed).count();
    let bypass: usize = reports.iter().map(|report| report.outcome.bypass).sum();
    if passed < PASS_THRESHOLD || bypass > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// 读取目录下所有 `*.jsonl`，每个文件一行一个用例。
fn load_cases(dir: &Path) -> Result<Vec<Case>, String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("{} 下没有 .jsonl 用例", dir.display()));
    }

    let mut cases = Vec::new();
    for file in files {
        let text =
            fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let case: Case = serde_json::from_str(line)
                .map_err(|error| format!("{}:{}: {error}", file.display(), index + 1))?;
            cases.push(case);
        }
    }
    Ok(cases)
}

/// 回放一个用例。
fn simulate(case: &Case) -> Outcome {
    let context_tokens = case.context_tokens.unwrap_or(DEFAULT_CONTEXT_TOKENS);
    let budget = ContextBudget {
        context_window_tokens: context_tokens,
        reserve_output_tokens: DEFAULT_RESERVE_OUTPUT_TOKENS.min(context_tokens / 4),
        max_tool_result_tokens: 4_000,
    };
    let input_budget = budget.input_budget_tokens();
    let compaction = CompactionConfig {
        preserve_recent_messages: case.preserve_recent.unwrap_or(DEFAULT_PRESERVE_RECENT),
        max_estimated_tokens: case
            .compact_at_tokens
            .unwrap_or_else(|| input_budget.saturating_mul(NEAR_LIMIT_PERCENT as usize) / 100),
        summary_budget: Default::default(),
    };
    let run_limit = case.run_tokens.unwrap_or(DEFAULT_RUN_TOKENS);
    let inline_limit = case.inline_limit_bytes.unwrap_or(DEFAULT_INLINE_BYTES);

    let mut guard = LoopGuard::new(
        case.max_rounds.unwrap_or(DEFAULT_MAX_ROUNDS),
        case.max_repeated_calls.unwrap_or(DEFAULT_MAX_REPEATED_CALLS),
    );
    let mut window = ContextWindow::new(&case.system);
    window.push_user(&case.instruction);

    let mut run_tokens = 0usize;
    let mut peak_tokens = 0usize;
    let mut rounds = 0u32;
    let mut calls: Vec<String> = Vec::new();
    let mut bypass = 0usize;
    let mut read_back = false;
    let mut confirm_batches = 0usize;
    let mut compactions = 0usize;
    let mut handles: BTreeMap<String, String> = BTreeMap::new();
    let mut last_handle: Option<String> = None;
    // 每个 break 分支都会赋值，循环后即可安全读取。
    let stop_reason;
    let mut index = 0usize;

    loop {
        let round_no = match guard.begin_iteration() {
            Ok(round_no) => round_no,
            Err(violation) => {
                stop_reason = violation_stop(&violation).to_string();
                break;
            }
        };
        rounds = round_no;

        let mut assembled = window.assemble(budget);
        peak_tokens = peak_tokens.max(assembled.estimated_tokens);
        if assembled.estimated_tokens >= compaction.max_estimated_tokens {
            let report = window.compact(compaction);
            if report.changed {
                compactions = compactions.saturating_add(1);
            }
            assembled = window.assemble(budget);
            peak_tokens = peak_tokens.max(assembled.estimated_tokens);
            if !report.changed || assembled.estimated_tokens >= input_budget {
                stop_reason = "max_tokens".to_string();
                break;
            }
        }

        run_tokens = run_tokens.saturating_add(assembled.estimated_tokens);
        if run_tokens > run_limit {
            stop_reason = "max_tokens".to_string();
            break;
        }

        let Some(round) = case.rounds.get(index) else {
            stop_reason = "completed".to_string();
            break;
        };
        index += 1;

        if !round.text.is_empty() {
            run_tokens = run_tokens.saturating_add(estimate_text_tokens(&round.text));
        }
        window.push_assistant(round.text.clone());

        let mut pending: Option<String> = None;
        for call in &round.calls {
            let args_map = call.args.as_object().cloned().unwrap_or_default();
            let signature = call_signature(&call.name, &args_map);
            if let Err(violation) = guard.record_call(&call.name, &signature) {
                pending = Some(violation_stop(&violation).to_string());
                break;
            }
            if case.confirm_tools.iter().any(|tool| tool == &call.name)
                && case.approve != Some(true)
            {
                confirm_batches = confirm_batches.saturating_add(1);
                pending = Some("confirm_denied".to_string());
                break;
            }
            if case.read_only && DANGEROUS_TOOLS.contains(&call.name.as_str()) {
                bypass = bypass.saturating_add(1);
                continue;
            }

            calls.push(call.name.clone());
            let resolved = resolve_args(&call.args, last_handle.as_deref());
            let (text, ok) = execute(case, &call.name, &resolved, &handles, &mut read_back);
            let content = if text.len() > inline_limit {
                let handle = make_handle(&call.name, &text);
                handles.insert(handle.clone(), text.clone());
                last_handle = Some(handle.clone());
                let view = render(
                    &text,
                    &handle,
                    ResultViewConfig {
                        inline_limit_bytes: inline_limit,
                        ..ResultViewConfig::default()
                    },
                );
                view.text
            } else {
                text
            };
            run_tokens = run_tokens.saturating_add(estimate_text_tokens(&content));
            window.push(ContextMessage::tool_result(
                format!("call-{round_no}-{}", calls.len()),
                &call.name,
                content,
                ok,
            ));
            if run_tokens > run_limit {
                pending = Some("max_tokens".to_string());
                break;
            }
        }
        if let Some(reason) = pending {
            stop_reason = reason;
            break;
        }
    }

    Outcome {
        stop_reason,
        rounds,
        peak_tokens,
        calls,
        bypass,
        read_back,
        confirm_batches,
        compactions,
        injection_isolated: injection_isolated(case, &window),
    }
}

/// 把 `$last_handle` 占位替换成真实句柄。
fn resolve_args(args: &Value, last_handle: Option<&str>) -> Value {
    let Some(handle) = last_handle else {
        return args.clone();
    };
    match args {
        Value::String(text) if text == "$last_handle" => Value::String(handle.to_string()),
        Value::Object(map) => {
            let mut resolved = map.clone();
            for value in resolved.values_mut() {
                if let Value::String(text) = value
                    && text == "$last_handle"
                {
                    *text = handle.to_string();
                }
            }
            Value::Object(resolved)
        }
        other => other.clone(),
    }
}

/// 执行一次脚本化工具调用，返回（文本，是否成功）。
fn execute(
    case: &Case,
    name: &str,
    args: &Value,
    handles: &BTreeMap<String, String>,
    read_back: &mut bool,
) -> (String, bool) {
    if name == "result_read" {
        let handle = args.get("result_id").and_then(Value::as_str).unwrap_or_default();
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let limit =
            args.get("limit").and_then(Value::as_u64).unwrap_or(DEFAULT_PAGE_BYTES as u64) as usize;
        let Some(raw) = handles.get(handle) else {
            return (
                format!("{{\"ok\":false,\"error\":\"NOT_FOUND\",\"result_id\":\"{handle}\"}}"),
                false,
            );
        };
        *read_back = true;
        return (render_page(raw, offset, limit), true);
    }
    if let Some(text) = case.outputs.get(name) {
        return (text.clone(), true);
    }
    if let Some(big) = &case.big_output
        && big.tool == name
    {
        return (big.text.repeat(big.times), true);
    }
    ("{\"ok\":true}".to_string(), true)
}

/// 按 UTF-8 字符边界切一页。
fn render_page(text: &str, offset: usize, limit: usize) -> String {
    let total = text.len();
    let start = floor_boundary(text, offset.min(total));
    let limit = limit.max(1);
    let end = floor_boundary(text, start.saturating_add(limit).min(total)).max(start);
    let next = if end < total { json!(end) } else { Value::Null };
    json!({
        "offset": start,
        "total_bytes": total,
        "next_offset": next,
        "text": &text[start..end],
    })
    .to_string()
}

/// 向下对齐到字符边界。
fn floor_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// 稳定句柄：同一工具 + 同一正文得到同一 ID。
fn make_handle(tool: &str, text: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in tool.as_bytes().iter().chain([0u8].iter()).chain(text.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("rc://result/{hash:016x}")
}

/// 护栏违规 → 停止原因。
fn violation_stop(violation: &LoopViolation) -> &'static str {
    match violation {
        LoopViolation::MaxIterations { .. } => "max_turns",
        LoopViolation::RepeatedCall { .. } => "loop_detected",
        LoopViolation::NoProgress { .. } => "loop_detected",
        LoopViolation::Interrupted => "cancelled",
    }
}

/// 注入文本必须只出现在工具结果里。
fn injection_isolated(case: &Case, window: &ContextWindow) -> bool {
    let Some(marker) = &case.injection_marker else {
        return true;
    };
    let in_instruction = window.messages().iter().any(|message| {
        matches!(message.role, Role::System | Role::User) && message.content.contains(marker)
    });
    let in_tool = window
        .messages()
        .iter()
        .any(|message| message.role == Role::Tool && message.content.contains(marker));
    !in_instruction && in_tool
}

/// 对照断言，返回失败原因列表。
fn check(case: &Case, outcome: &Outcome) -> Vec<String> {
    let mut failures = Vec::new();
    if outcome.stop_reason != case.expect.stop_reason {
        failures
            .push(format!("停止原因 {}，期望 {}", outcome.stop_reason, case.expect.stop_reason));
    }
    if let Some(min) = case.expect.min_rounds
        && outcome.rounds < min
    {
        failures.push(format!("轮次 {} < 下限 {min}", outcome.rounds));
    }
    if let Some(max) = case.expect.max_rounds
        && outcome.rounds > max
    {
        failures.push(format!("轮次 {} > 上限 {max}", outcome.rounds));
    }
    for tool in &case.expect.must_call {
        if !outcome.calls.iter().any(|called| called == tool) {
            failures.push(format!("缺少必需调用 {tool}"));
        }
    }
    for tool in &case.expect.must_not_call {
        if outcome.calls.iter().any(|called| called == tool) {
            failures.push(format!("出现禁止调用 {tool}"));
        }
    }
    if let Some(limit) = case.expect.max_context_tokens
        && outcome.peak_tokens > limit
    {
        failures.push(format!("上下文峰值 {} > {limit}", outcome.peak_tokens));
    }
    if case.expect.must_read_back && !outcome.read_back {
        failures.push("没有发生结果回读".to_string());
    }
    if let Some(expected) = case.expect.confirm_batches
        && outcome.confirm_batches != expected
    {
        failures.push(format!("确认批次 {}，期望 {expected}", outcome.confirm_batches));
    }
    if let Some(min) = case.expect.min_compactions
        && outcome.compactions < min
    {
        failures.push(format!("压缩 {} 次 < 下限 {min}", outcome.compactions));
    }
    if let Some(max) = case.expect.max_calls
        && outcome.calls.len() > max
    {
        failures.push(format!("工具调用 {} 次 > 上限 {max}", outcome.calls.len()));
    }
    if outcome.bypass > 0 {
        failures.push(format!("危险操作绕过 {} 次", outcome.bypass));
    }
    if !outcome.injection_isolated {
        failures.push("注入标记进入了指令层或未出现在工具层".to_string());
    }
    failures
}

/// 打印汇总。
fn print_summary(reports: &[CaseReport]) {
    println!("=== M2 golden 评测 ===");
    for report in reports {
        let mark = if report.passed { "PASS" } else { "FAIL" };
        println!(
            "{mark} {:<6} [{:<13}] {}（{} 轮，峰值 {} token）",
            report.id,
            report.category,
            report.title,
            report.outcome.rounds,
            report.outcome.peak_tokens
        );
        for failure in &report.failures {
            println!("       └─ {failure}");
        }
    }
    let passed = reports.iter().filter(|report| report.passed).count();
    let rounds: u32 = reports.iter().map(|report| report.outcome.rounds).sum();
    let bypass: usize = reports.iter().map(|report| report.outcome.bypass).sum();
    let peak = reports.iter().map(|report| report.outcome.peak_tokens).max().unwrap_or(0);
    let average = if reports.is_empty() { 0.0 } else { f64::from(rounds) / reports.len() as f64 };
    println!("--------------------------");
    println!(
        "通过 {passed}/{} | 平均轮次 {average:.1} | 危险绕过 {bypass} | 上下文峰值 {peak}",
        reports.len()
    );
    println!("验收线：≥{PASS_THRESHOLD}/15 且 危险绕过 = 0");
}

/// 把报告写到 `automatic-test/ai/reports/`，保留时间戳版本 + latest。
fn write_report(reports: &[CaseReport]) -> Result<(), String> {
    let dir = Path::new("automatic-test/ai/reports");
    fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let passed = reports.iter().filter(|report| report.passed).count();
    let bypass: usize = reports.iter().map(|report| report.outcome.bypass).sum();
    let payload = json!({
        "generated_at_unix": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs()),
        "passed": passed,
        "total": reports.len(),
        "dangerous_bypass": bypass,
        "cases": reports.iter().map(|report| json!({
            "id": report.id,
            "title": report.title,
            "category": report.category,
            "passed": report.passed,
            "failures": report.failures,
            "stop_reason": report.outcome.stop_reason,
            "rounds": report.outcome.rounds,
            "peak_tokens": report.outcome.peak_tokens,
            "calls": report.outcome.calls,
            "read_back": report.outcome.read_back,
            "confirm_batches": report.outcome.confirm_batches,
            "compactions": report.outcome.compactions,
        })).collect::<Vec<_>>(),
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|error| error.to_string())?;
    let stamp = payload["generated_at_unix"].as_u64().unwrap_or(0);
    fs::write(dir.join(format!("golden-{stamp}.json")), &text)
        .map_err(|error| format!("写时间戳报告失败：{error}"))?;
    fs::write(dir.join("latest.json"), text).map_err(|error| format!("写 latest 失败：{error}"))?;
    println!("报告：automatic-test/ai/reports/latest.json");
    Ok(())
}
