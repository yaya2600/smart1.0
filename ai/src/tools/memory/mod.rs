//! `memory_search` / `memory_write`：AI 长期记忆的读写入口。
//!
//! 记忆分四个作用域，互相隔离：
//! - `run`（外部别名 `session`）：本次 run 内有效，服务端自动把 run_id 填成作用域键；
//! - `agent`：按 agent 隔离，跨 run 复用同一台主机的事实；
//! - `engagement`（外部别名 `project`）：整个交战共享，只有一个固定桶（`default`）；
//! - `global`：跨项目通用知识，同样只有一个固定桶；AI 可直接写入，写入会打审计。
//!
//! 写入口默认按「不可信」落库：工具输出可能夹带目标主机上的提示注入文本，
//! 只有操作员明确标 `trusted` 才升格。正文命中口令 / 密钥等形态时直接拒绝，
//! 避免把凭据抄进一张会被反复注入上下文的表。
//!
//! 单机单用户形态下不再有角色门禁：作用域隔离靠 `scope_key`，不靠 RBAC。

use serde_json::{Value, json};

use super::super::memory::{MAX_MEMORY_LIST_LIMIT, MemorySource, MemoryStore, NewMemory};
use super::super::types::{ToolError, ToolOutcome};
use super::{Args, ToolContext, coerce_agent_id};

mod scope;

pub use scope::{ENGAGEMENT_SCOPE_KEY, GLOBAL_SCOPE_KEY};
use scope::{read_scope, read_trust, resolve_scope_key};

/// 检索默认返回条数：20 条，够回答「之前记过什么」又不至于挤满上下文。
pub const DEFAULT_SEARCH_LIMIT: u64 = 20;
/// 错误码：本次调用没有绑定记忆库（run 未接数据库）。
const CODE_UNAVAILABLE: &str = "MEMORY_UNAVAILABLE";
/// 错误码：存储层拒绝写入或查询失败（含敏感内容拦截）。
const CODE_REJECTED: &str = "MEMORY_REJECTED";
/// 错误码：要遗忘的条目不存在（`id` 写错、标题对不上，或早已被删）。
const CODE_NOT_FOUND: &str = "MEMORY_NOT_FOUND";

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
/// 写入成功后由存储层补一条 `ai.memory.written` 审计：只记作用域、标题、
/// 类型与来源，不落正文，避免把目标主机上的敏感文本抄进审计库。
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

    Ok(ToolOutcome::text(json!({
        "written": true,
        "entry": outcome.entry,
        // 疑似重复时回传提示供操作员核对；`null` 表示没有发现。
        "merge_hint": outcome.merge_hint,
    })))
}

/// 执行一次遗忘。
///
/// 定位方式二选一：`id` 精确命中，或 `title` 配合作用域按归一化标题命中。
/// 删除一律走软删（写 `deleted_at` 墓碑，30 天内可恢复），所以这里不设确认参数：
/// 操作员发命令就是要它生效，多一道闸门只会让模型空转。
pub async fn run_forget(context: &ToolContext<'_>, args: &Value) -> Result<ToolOutcome, ToolError> {
    let reader = Args::new(args);
    let scope = read_scope(&reader)?;
    // 与写入口同一顺序：先判记忆库可用，再判参数，报错才贴近真实原因。
    let store = require_store(context)?;
    let scope_key = resolve_scope_key(&reader, context, scope)?;
    let id = reader.optional_u64("id", 1, i64::MAX as u64)?;
    let title = reader.optional_str("title")?;

    // 删除前抓到的那条记忆，只用于回执与审计预览；抓不到不影响删除
    // （条目可能已归档，归档行 delete 仍会命中）。
    let snapshot;
    // id 优先于 title：两者同时给出时按 id 精确删除，避免标题歧义删错条目。
    let (matched_by, forgotten_id, forgotten_title) = if let Some(raw_id) = id {
        let id = i64::try_from(raw_id).map_err(|_| ToolError::invalid("`id` 超出可存储范围"))?;
        // 先读一遍拿标题：delete 只回布尔值，回执里没有标题就说不清删了什么。
        let found = store
            .list(scope, &scope_key, MAX_MEMORY_LIST_LIMIT)
            .await
            .map_err(|error| ToolError::new(CODE_REJECTED, error))?
            .into_iter()
            .find(|entry| entry.id == id);
        let title = found.as_ref().map(|entry| entry.title.clone());
        let deleted = store
            .delete(scope, &scope_key, id)
            .await
            .map_err(|error| ToolError::new(CODE_REJECTED, error))?;
        if !deleted {
            return Err(ToolError::new(CODE_NOT_FOUND, format!("没有 id={id} 的记忆")));
        }
        snapshot = found;
        ("id", id, title)
    } else if let Some(title) = title {
        let Some(entry) = store
            .forget_by_title(scope, &scope_key, title)
            .await
            .map_err(|error| ToolError::new(CODE_REJECTED, error))?
        else {
            return Err(ToolError::new(
                CODE_NOT_FOUND,
                format!("作用域里没有标题为 {title:?} 的记忆"),
            ));
        };
        let id = entry.id;
        let title = entry.title.clone();
        snapshot = Some(entry);
        ("title", id, Some(title))
    } else {
        return Err(ToolError::invalid("必须提供 `id`，或提供 `title` 配合作用域定位"));
    };

    // 审计记定位信息 + 正文前若干字：能复盘删了什么，又不把整段敏感正文抄进日志。
    const PREVIEW_CHARS: usize = 80;
    let preview = snapshot
        .as_ref()
        .map(|entry| entry.content.chars().take(PREVIEW_CHARS).collect::<String>())
        .unwrap_or_default();
    tracing::info!(
        operator = context.operator,
        run_id = context.run_id,
        scope = scope.as_str(),
        scope_key = %scope_key,
        matched_by,
        id = forgotten_id,
        title = forgotten_title.as_deref().unwrap_or_default(),
        preview = %preview,
        "记忆已遗忘"
    );

    Ok(ToolOutcome::text(json!({
        "forgotten": true,
        "matched_by": matched_by,
        "scope": scope.as_str(),
        "scope_key": scope_key,
        "id": forgotten_id,
        "title": forgotten_title,
        "soft_delete": true,
    })))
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

    /// 未绑定记忆库时两个工具都必须给出明确错误码。
    #[tokio::test]
    async fn unbound_store_reports_unavailable() {
        let context = ToolContext::new("test-key", 1024);
        let search = json!({ "query": "域控" });
        assert_eq!(run_search(&context, &search).await.expect_err("未绑定").code, CODE_UNAVAILABLE);
        let write = json!({ "title": "t", "content": "c" });
        assert_eq!(run_write(&context, &write).await.expect_err("未绑定").code, CODE_UNAVAILABLE);
    }

    /// 未绑定记忆库时遗忘也必须给出明确错误码。
    #[tokio::test]
    async fn unbound_forget_reports_unavailable() {
        let context = ToolContext::new("test-key", 1024);
        let args = json!({ "id": 1 });
        assert_eq!(run_forget(&context, &args).await.expect_err("未绑定").code, CODE_UNAVAILABLE);
    }

    /// 按 id 与按标题两条遗忘路径都要生效；重复遗忘同一 id 报「不存在」。
    #[tokio::test]
    async fn forget_soft_deletes_by_id_and_title() {
        let database = smartlink_database::Database::connect_in_memory().await.expect("内存数据库");
        let store = MemoryStore::new(database.pool().clone());
        let context = ToolContext::new("tester", 1024).with_memory(Some(&store), "run-1");

        let written = run_write(
            &context,
            &json!({ "title": "端口结论", "content": "目标主机开放 8080 端口" }),
        )
        .await
        .expect("写入应成功");
        let id = written.structured["entry"]["id"].as_i64().expect("写入回执应带 id");
        let before = run_search(&context, &json!({ "query": "端口" })).await.expect("检索");
        assert_eq!(before.structured["count"], 1, "遗忘前应能检索到");

        let forgotten = run_forget(&context, &json!({ "id": id })).await.expect("按 id 遗忘");
        assert_eq!(forgotten.structured["matched_by"], "id");
        let after = run_search(&context, &json!({ "query": "端口" })).await.expect("检索");
        assert_eq!(after.structured["count"], 0, "遗忘后检索必须为空");
        assert_eq!(
            run_forget(&context, &json!({ "id": id })).await.expect_err("重复遗忘").code,
            CODE_NOT_FOUND
        );

        run_write(&context, &json!({ "title": "备用入口", "content": "备用入口监听 2222" }))
            .await
            .expect("再写一条");
        let by_title =
            run_forget(&context, &json!({ "title": "备用入口" })).await.expect("按标题遗忘");
        assert_eq!(by_title.structured["matched_by"], "title");
        let gone = run_search(&context, &json!({ "query": "备用入口" })).await.expect("检索");
        assert_eq!(gone.structured["count"], 0, "标题路径遗忘后检索必须为空");
    }

    /// 检索条数越界必须报参数错误，而不是静默截断。
    #[tokio::test]
    async fn search_limit_is_bounded() {
        let context = ToolContext::new("test-key", 1024);
        let args = json!({ "query": "x", "limit": max_limit() + 1 });
        assert_eq!(run_search(&context, &args).await.expect_err("越界").code, "INVALID_ARGS");
    }
}
