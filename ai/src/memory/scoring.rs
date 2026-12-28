//! 长期记忆的排序打分、近重复相似度、敏感形态拦截与导出结构校验。
//!
//! 从 memory.rs 拆出纯计算与行映射函数，便于独立维护与测试。

use std::collections::HashSet;

use serde_json::Value;
use sqlx::{Row, sqlite::SqliteRow};

use super::types::*;

/// 检索时最多使用的关键词数量。
const MAX_QUERY_TOKENS: usize = 12;
/// 中文无空格按二元组切词的最短长度；单字符无区分度直接丢弃。
const MIN_CJK_QUERY_CHARS: usize = 2;

/// 判断字符是否落在 CJK 统一表意文字基本区。
fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}

/// 把自然语言查询切成检索词（英文保原词、中文长词拆相邻二元组）。
pub(crate) fn query_tokens(query: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for word in query.split_whitespace() {
        if word.chars().count() < MIN_CJK_QUERY_CHARS {
            continue;
        }
        let chars: Vec<char> = word.chars().collect();
        if chars.iter().any(|ch| is_cjk(*ch)) && chars.len() > MIN_CJK_QUERY_CHARS {
            tokens.extend(
                chars
                    .windows(MIN_CJK_QUERY_CHARS)
                    .map(|pair| pair.iter().collect::<String>().to_lowercase()),
            );
        } else {
            tokens.push(word.to_lowercase());
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    tokens.retain(|token| seen.insert(token.clone()));
    tokens.truncate(MAX_QUERY_TOKENS);
    tokens
}

/// 把数据库行转换成记忆条目。
pub(super) fn entry_from_row(row: &SqliteRow) -> Result<MemoryEntry, sqlx::Error> {
    Ok(MemoryEntry {
        id: row.try_get("id")?,
        scope: row.try_get("scope")?,
        scope_key: row.try_get("scope_key")?,
        agent_id: row.try_get("agent_id")?,
        title: row.try_get("title")?,
        content: row.try_get("content")?,
        source: row.try_get("source")?,
        trust: row.try_get("trust")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        expires_at: row.try_get("expires_at")?,
        kind: row.try_get("kind")?,
        confidence: row.try_get("confidence")?,
        provenance: row.try_get("provenance")?,
        source_run_id: row.try_get("source_run_id")?,
        superseded_by: row.try_get("superseded_by")?,
        deleted_at: row.try_get("deleted_at")?,
        last_hit_at: row.try_get("last_hit_at")?,
        archived_at: row.try_get("archived_at")?,
    })
}

/// 计算作用域对应的过期时间；0 表示不过期。
pub(super) fn expiry_for(scope: MemoryScope, now: i64) -> i64 {
    match scope {
        // run 记忆由 run 结束清理，不设时间过期。
        MemoryScope::Run => 0,
        // agent 记忆默认保留 30 天，覆盖同一台主机的多次会话。
        MemoryScope::Agent => now.saturating_add(AGENT_MEMORY_TTL_MS),
        // engagement 记忆由操作员手动清理。
        MemoryScope::Engagement => 0,
        // global 是跨项目通用知识，由用户手动清理，同样不设过期。
        MemoryScope::Global => 0,
    }
}

/// 归一化记忆类型：空串或未知值一律按 `fact` 处理。
pub(super) fn normalize_kind(raw: &str) -> &'static str {
    if raw.trim().is_empty() {
        return DEFAULT_MEMORY_KIND;
    }
    MemoryKind::parse(raw).as_str()
}

/// 归一化置信度：缺省 0.5，非有限值按缺省，越界夹到 [0,1]。
pub(super) fn normalize_confidence(raw: Option<f64>) -> f64 {
    match raw {
        Some(value) if value.is_finite() => {
            value.clamp(MIN_MEMORY_CONFIDENCE, MAX_MEMORY_CONFIDENCE)
        }
        _ => DEFAULT_MEMORY_CONFIDENCE,
    }
}

/// 归一化标题键：转小写、去掉所有空白、剥掉句尾标点。
///
/// 只做「同一句话的不同写法」这一层归一，不做同义词替换——
/// 语义判断交给相似度提示，避免把不同结论误合并。
pub(super) fn normalize_title_key(title: &str) -> String {
    /// 句尾标点：中英文标点混用很常见，一并剥掉。
    const TRAILING_PUNCTUATION: &[char] =
        &['。', '．', '.', '！', '!', '？', '?', '：', ':', '；', ';', '，', ',', '、'];
    let lowered: String = title.to_lowercase().chars().filter(|ch| !ch.is_whitespace()).collect();
    lowered.trim_end_matches(TRAILING_PUNCTUATION).to_owned()
}

/// 文本相似度：字符二元组（shingle）的 Dice 系数，返回 0..1。
///
/// 阈值取得很高，只会命中「几乎逐字相同」的文本，因此不需要词典或分词；
/// 任一侧不足两个字符时切不出二元组，退回精确相等判断。
pub(super) fn text_similarity(left: &str, right: &str) -> f64 {
    /// 把文本切成去空白后的字符二元组集合。
    fn shingles(text: &str) -> HashSet<String> {
        let chars: Vec<char> = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        chars.windows(SIMILARITY_SHINGLE_CHARS).map(|window| window.iter().collect()).collect()
    }
    let left_set = shingles(left);
    let right_set = shingles(right);
    if left_set.is_empty() || right_set.is_empty() {
        return if left == right { 1.0 } else { 0.0 };
    }
    let shared = left_set.intersection(&right_set).count();
    let total = left_set.len() + right_set.len();
    // 两个非空集合的长度和必然大于 0，这里不会除以零。
    (2.0 * shared as f64) / total as f64
}

/// 按命中位置计算归一化相似度：标题 > agent_id > 正文。
///
/// 返回值在 `(0, 1]`：每个检索词最多贡献标题满权重，再除以理论上限。
/// 归一化后不同长度的查询可以直接比较，也方便与时间、置信度相乘。
pub(super) fn score_entry(entry: &MemoryEntry, tokens: &[String]) -> f64 {
    let title = entry.title.to_lowercase();
    let agent_id = entry.agent_id.to_lowercase();
    let content = entry.content.to_lowercase();
    let weighted: f64 = tokens
        .iter()
        .map(|token| {
            let mut score = 0.0;
            if title.contains(token.as_str()) {
                score += TITLE_MATCH_WEIGHT;
            }
            if agent_id.contains(token.as_str()) {
                score += AGENT_MATCH_WEIGHT;
            }
            if content.contains(token.as_str()) {
                score += CONTENT_MATCH_WEIGHT;
            }
            score
        })
        .sum();
    let max_score = tokens.len() as f64 * TITLE_MATCH_WEIGHT;
    if max_score <= 0.0 {
        return 0.0;
    }
    (weighted / max_score).clamp(0.0, 1.0)
}

/// 计算综合排序分：相似度 × 时间衰减 × 置信度。
///
/// 时间衰减以 `updated_at` 为基准，按 90 天半衰期指数下降；未来时间戳
/// 按“刚更新”处理。该分数只影响排序，不参与过滤，也不删除任何条目。
pub(super) fn ranking_score(entry: &MemoryEntry, similarity: f64, now: i64) -> f64 {
    let age_ms = now.saturating_sub(entry.updated_at);
    let recency = RECENCY_DECAY_BASE.powf(age_ms as f64 / RECENCY_HALF_LIFE_MS as f64);
    let confidence = entry.confidence.clamp(MIN_CONFIDENCE_WEIGHT, MAX_MEMORY_CONFIDENCE);
    similarity * recency * confidence
}

/// 检出敏感信息形态；返回命中的中文标签。
///
/// 这是启发式防线，不是完整的凭据扫描器：目标是拦住最常见的误存，
/// 让凭据留在凭据库里而不是 AI 记忆中。
pub fn find_sensitive(text: &str) -> Option<&'static str> {
    let lowered = text.to_lowercase();
    // 关键词类：出现即视为敏感，宁可误拦也不放过。
    const KEYWORDS: &[(&str, &str)] = &[
        ("password", "密码字段"),
        ("passwd", "密码字段"),
        ("token", "令牌字段"),
        ("secret", "密钥字段"),
        ("api-key", "API 密钥"),
        ("api_key", "API 密钥"),
        ("authorization:", "认证头"),
        ("cookie:", "Cookie 头"),
    ];
    for (needle, label) in KEYWORDS {
        if lowered.contains(needle) {
            return Some(label);
        }
    }
    // 私钥块：同时出现 BEGIN 与 PRIVATE KEY。
    if lowered.contains("begin") && lowered.contains("private key") {
        return Some("私钥");
    }
    // 常见云厂商 / 平台密钥前缀。
    for (needle, label) in [("sk-", "平台密钥"), ("ghp_", "GitHub 令牌"), ("akia", "AWS 访问密钥")]
    {
        if lowered.contains(needle) {
            return Some(label);
        }
    }
    None
}

/// 校验导出 JSON 的结构；失败时返回中文原因。
///
/// 供导出前自检，也可被导入方复用：版本、时间戳、条目字段类型与
/// scope/source/trust 白名单全部检查。
///
/// # Errors
///
/// 顶层不是对象、缺字段、类型不符或枚举值不在白名单时返回错误。
pub fn validate_export(value: &Value) -> Result<(), String> {
    let object = value.as_object().ok_or_else(|| "导出内容必须是 JSON 对象".to_owned())?;
    let version = object
        .get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| "导出内容缺少整数 version".to_owned())?;
    if version != MEMORY_EXPORT_VERSION {
        return Err(format!("不支持的记忆导出版本 {version}"));
    }
    object
        .get("exported_at")
        .and_then(Value::as_i64)
        .ok_or_else(|| "导出内容缺少整数 exported_at".to_owned())?;
    let entries = object
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| "导出内容缺少 entries 数组".to_owned())?;
    for (index, entry) in entries.iter().enumerate() {
        let entry = entry.as_object().ok_or_else(|| format!("entries[{index}] 不是对象"))?;
        for field in [
            "scope",
            "scope_key",
            "agent_id",
            "title",
            "content",
            "source",
            "trust",
            "kind",
            "provenance",
            "source_run_id",
        ] {
            if !entry.get(field).is_some_and(Value::is_string) {
                return Err(format!("entries[{index}].{field} 必须是字符串"));
            }
        }
        for field in [
            "id",
            "created_at",
            "updated_at",
            "expires_at",
            "deleted_at",
            "last_hit_at",
            "archived_at",
        ] {
            if entry.get(field).and_then(Value::as_i64).is_none() {
                return Err(format!("entries[{index}].{field} 必须是整数"));
            }
        }
        // 置信度是浮点；JSON 里的整数字面量也接受，不在类型宽度上挑刺。
        if entry.get("confidence").and_then(Value::as_f64).is_none() {
            return Err(format!("entries[{index}].confidence 必须是数字"));
        }
        // superseded_by 只有两种合法形态：整数（已被某条取代）或 null（当前有效）。
        match entry.get("superseded_by") {
            None | Some(Value::Null) => {}
            Some(value) if value.as_i64().is_some() => {}
            Some(_) => return Err(format!("entries[{index}].superseded_by 必须是整数或 null")),
        }
        let scope = entry["scope"].as_str().unwrap_or_default();
        if !matches!(scope, "run" | "agent" | "engagement" | "global") {
            return Err(format!("entries[{index}].scope 取值非法：{scope}"));
        }
        let kind = entry["kind"].as_str().unwrap_or_default();
        if !matches!(kind, "fact" | "preference" | "procedure" | "outcome" | "lesson") {
            return Err(format!("entries[{index}].kind 取值非法：{kind}"));
        }
        let source = entry["source"].as_str().unwrap_or_default();
        if !matches!(source, "tool" | "user" | "skill" | "distill") {
            return Err(format!("entries[{index}].source 取值非法：{source}"));
        }
        let trust = entry["trust"].as_str().unwrap_or_default();
        if !matches!(trust, "trusted" | "untrusted") {
            return Err(format!("entries[{index}].trust 取值非法：{trust}"));
        }
    }
    Ok(())
}

/// 当前 Unix 毫秒；与知识库、审计日志共用同一时间基准。
pub(super) fn now_ms() -> i64 {
    i64::try_from(crate::time::now_ms()).unwrap_or(i64::MAX)
}

/// 按字符数截断，避免多字节字符被切坏。
pub(super) fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

/// 列表条数收敛到 [1, 200]，防止接口一次拉爆内存。
pub(super) fn clamp_list_limit(limit: usize) -> usize {
    limit.clamp(1, MAX_MEMORY_LIST_LIMIT)
}
