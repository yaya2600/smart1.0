//! `memory_search` / `memory_write`：AI 长期记忆的读写入口。
//!
//! 记忆分四个作用域，互相隔离：
//! - `run`（外部别名 `session`）：本次 run 内有效，服务端自动把 run_id 填成作用域键；
//! - `agent`：按 agent 隔离，跨 run 复用同一台主机的事实；
//! - `engagement`（外部别名 `project`）：整个交战共享，只有一个固定桶（`default`）；
//! - `global`：跨项目通用知识，同样只有一个固定桶，AI 自主写入需人工确认。
//!
//! 写入口默认按「不可信」落库：工具输出可能夹带目标主机上的提示注入文本，
//! 只有操作员明确标 `trusted` 才升格。正文命中口令 / 密钥等形态时直接拒绝，
//! 避免把凭据抄进一张会被反复注入上下文的表。

use serde_json::{Value, json};
use tracing::warn;

use crate::audit::{AuditDetails, AuditResultStatus, record_operator_action};

use super::super::memory::{
    MAX_MEMORY_LIST_LIMIT, MemoryScope, MemorySource, MemoryStore, MemoryTrust, NewMemory,
};
use super::super::types::{ToolError, ToolOutcome};
use super::{Args, ToolContext, coerce_agent_id};

/// 检索默认返回条数：20 条，够回答「之前记过什么」又不至于挤满上下文。
pub const DEFAULT_SEARCH_LIMIT: u64 = 20;
/// engagement 作用域固定键：v1 不按交战分桶。
pub const ENGAGEMENT_SCOPE_KEY: &str = "default";
/// global 作用域固定键：跨项目知识只有一个桶，与具体交战无关。
pub const GLOBAL_SCOPE_KEY: &str = "default";
/// 错误码：本次调用没有绑定记忆库（run 未接数据库）。
const CODE_UNAVAILABLE: &str = "MEMORY_UNAVAILABLE";
/// 错误码：存储层拒绝写入或查询失败（含敏感内容拦截）。
const CODE_REJECTED: &str = "MEMORY_REJECTED";

/// 执行一次检索。
///
/// 只读动作，不走人工确认；没有命中就返回空表，绝不回退成「最近记忆」。
///
/// 传 `history_of=<标题>` 时改走历史链：同标题新值覆盖旧值时旧版本被标
/// `superseded_by`，普通检索只看得到新值，只有这里能把旧结论翻出来。
pub async fn run_search(context: &ToolContext<'_>, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let scope = read_scope(&reader)?;
    let limit =
        to_usize(reader.optional_u64("limit", 1, max_limit())?.unwrap_or(DEFAULT_SEARCH_LIMIT));
    let store = require_store(context)?;
    let scope_key = resolve_scope_key(&reader, context, scope)?;

    // 历史链分支：参数是标题而不是关键词，所以不走 search。
    if let Some(title) = reader.optional_str("history_of")? {
        let entries = store
            .history(scope, &scope_key, title, limit)
            .await
            .map_err(|error| ToolError::new(CODE_REJECTED, error))?;
        return Ok(ToolOutcome::text(json!({
            "scope": scope.as_str(),
            "scope_key": scope_key,
            "history_of": title,
            "count": entries.len(),
            "entries": entries,
        })));
    }

    let query = reader.required_str("query")?;
    let entries = store
        .search(scope, &scope_key, query, limit)
        .await
        .map_err(|error| ToolError::new(CODE_REJECTED, error))?;

    Ok(ToolOutcome::text(json!({
        "scope": scope.as_str(),
        "scope_key": scope_key,
        "query": query,
        "count": entries.len(),
        "entries": entries,
    })))
}

/// 执行一次写入。
///
/// 同作用域同标题（归一化后）视为更新：模型反复总结同一件事时不会堆出一串
/// 重复条目。完全新建的条目如果与同类旧条目高度相似，只在返回值里附一条
/// `merge_hint`，由操作员决定要不要合并，工具本身绝不自动合并两条结论。
///
/// 写入成功后补一条 `ai.memory.written` 审计：只记作用域、标题、类型与来源，
/// 不落正文，避免把目标主机上的敏感文本抄进审计库。
pub async fn run_write(context: &ToolContext<'_>, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let scope = read_scope(&reader)?;
    let title = reader.required_str("title")?;
    let content = reader.required_str("content")?;
    let trust = read_trust(&reader)?;
    // 先判可用性再判参数：记忆库没绑定时，直接告诉模型「这个能力不可用」，
    // 比抛一个「缺少 scope_key」更能说明问题，也和检索侧保持一致。
    let store = require_store(context)?;
    let scope_key = resolve_scope_key(&reader, context, scope)?;
    // agent 归属只是标注，engagement 作用域允许为空串。
    let agent_id = match args.get("agent") {
        None | Some(Value::Null) => String::new(),
        Some(value) => coerce_agent_id(value)?,
    };

    // 类型、置信度、证据来源都是可选项：缺省由存储层补 fact / 0.5 / 空串，
    // 只传 title + content 的老调用行为不变。
    let entry = NewMemory {
        title: title.to_owned(),
        content: content.to_owned(),
        kind: reader.optional_str("kind")?.unwrap_or_default().to_owned(),
        confidence: reader.optional_f64("confidence", 0.0, 1.0)?,
        provenance: reader.optional_str("provenance")?.unwrap_or_default().to_owned(),
        // 工具写入天然发生在一个 run 内，未显式给出时直接用当前 run_id。
        source_run_id: reader
            .optional_str("source_run_id")?
            .map(str::to_owned)
            .unwrap_or_else(|| context.run_id.to_owned()),
    };
    let outcome = store
        .write_with_hint(scope, &scope_key, &agent_id, &entry, MemorySource::Tool, trust)
        .await
        .map_err(|error| ToolError::new(CODE_REJECTED, error))?;

    // 工具层直写存储，绕开了 `ApiRuntime::memory_write` 自带的审计；
    // 不在这里补一条，模型自主写入就会在审计面上完全隐身。
    if let Some(database) = context.database {
        let details = AuditDetails {
            // agent 作用域才有归属；run / engagement / global 落空。
            agent_id: (!agent_id.is_empty()).then(|| agent_id.clone()),
            command: Some("ai.memory.written".to_owned()),
            parameters: Some(json!({
                "scope": scope.as_str(),
                "scope_key": scope_key,
                // 借用而非移动：函数末尾还要整体序列化 outcome.entry。
                "title": outcome.entry.title.as_str(),
                "kind": outcome.entry.kind.as_str(),
                "source": MemorySource::Tool.as_str(),
                "trust": trust.as_str(),
                // 与操作员经 API 写入区分，便于审计时定位来源路径。
                "via": "tool",
            })),
            result_status: AuditResultStatus::Success,
        };
        if let Err(error) = record_operator_action(
            database,
            context.operator,
            "ai.memory.written",
            "ai_memory",
            Some(outcome.entry.id.to_string()),
            details,
        )
        .await
        {
            warn!(%error, "AI 记忆工具写入审计落库失败");
        }
    }

    Ok(ToolOutcome::text(json!({
        "written": true,
        "entry": outcome.entry,
        // 疑似重复时回传提示供操作员核对；`null` 表示没有发现。
        "merge_hint": outcome.merge_hint,
    })))
}

/// 读取 `scope` 参数；缺省按 `run` 处理，未知值直接报错。
///
/// 不做静默降级：把本该写进 engagement 的内容落到 run，run 结束会被清掉，
/// 模型却以为记下了，这类「记了个空」比直接报错更难排查。
fn read_scope(reader: &Args<'_>) -> Result<MemoryScope, ToolError> {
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
fn read_trust(reader: &Args<'_>) -> Result<MemoryTrust, ToolError> {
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
fn resolve_scope_key(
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

/// 取出绑定的记忆库；未绑定说明当前 run 没有数据库。
fn require_store<'a>(context: &ToolContext<'a>) -> Result<&'a MemoryStore, ToolError> {
    context.memory.ok_or_else(|| ToolError::new(CODE_UNAVAILABLE, "记忆库未绑定数据库"))
}

/// `MAX_MEMORY_LIST_LIMIT` 的 u64 形式，供参数校验使用。
fn max_limit() -> u64 {
    u64::try_from(MAX_MEMORY_LIST_LIMIT).unwrap_or(u64::MAX)
}

/// 把已通过上界校验的条数转回 usize；越界时退回上限，不做截断猜测。
fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(MAX_MEMORY_LIST_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let context =
            ToolContext::new("test-key", red_cell_common::config::OperatorRole::Admin, 1024)
                .with_memory(None, "run-7");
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

    /// 未绑定记忆库时两个工具都必须给出明确错误码。
    #[tokio::test]
    async fn unbound_store_reports_unavailable() {
        let context =
            ToolContext::new("test-key", red_cell_common::config::OperatorRole::Admin, 1024);
        let search = json!({ "query": "域控" });
        assert_eq!(run_search(&context, &search).await.expect_err("未绑定").code, CODE_UNAVAILABLE);
        let write = json!({ "title": "t", "content": "c" });
        assert_eq!(run_write(&context, &write).await.expect_err("未绑定").code, CODE_UNAVAILABLE);
    }

    /// 工具层写入必须落 `ai.memory.written` 审计，且详情里不得出现记忆正文。
    #[tokio::test]
    async fn tool_write_records_audit_without_content() {
        let database = crate::database::Database::connect_in_memory().await.expect("内存库");
        let store = MemoryStore::new(database.pool().clone());
        let context =
            ToolContext::new("test-key", red_cell_common::config::OperatorRole::Admin, 1024)
                .with_memory(Some(&store), "run-audit")
                .with_database(Some(&database));
        let args = json!({
            "scope": "global",
            "title": "线索",
            "content": "正文-不应进审计",
            "kind": "fact",
        });
        let outcome = run_write(&context, &args).await.expect("写入成功");
        assert_eq!(outcome.structured["written"], json!(true));

        let entries = database
            .audit_log()
            .query_filtered(&crate::database::AuditLogFilter::default(), 100, 0)
            .await
            .expect("查询审计");
        assert_eq!(entries.len(), 1, "只应有一条写入审计");
        let entry = &entries[0];
        assert_eq!(entry.action, "ai.memory.written");
        assert_eq!(entry.target_kind, "ai_memory");
        let details = entry.details.as_ref().expect("审计详情");
        assert_eq!(details["parameters"]["scope"], json!("global"));
        assert_eq!(details["parameters"]["title"], json!("线索"));
        assert_eq!(details["parameters"]["via"], json!("tool"));
        // 正文绝不进审计：整段序列化反查，避免只比对单个字段而漏掉其它落点。
        let serialized = serde_json::to_string(details).expect("序列化审计详情");
        assert!(!serialized.contains("正文-不应进审计"), "审计详情泄漏了记忆正文");
    }
}
