//! AI 记忆存储：按作用域隔离的短期与长期记忆。
//!
//! 设计取舍：
//! 1. **四档作用域**——`run` 只在当前 run 内有效，`agent` 按 agent 隔离并
//!    默认 30 天过期，`engagement` 是整个交战共享的长期记忆，`global`
//!    是跨项目复用的通用知识（AI 可直接写入，会打审计）；不同作用域的写入互不可见，
//!    避免把 A 主机的结论带到 B 主机上；
//! 2. **按标题去重**——同一作用域内同标题视为同一条记忆，重复写入只更新
//!    内容与时间，防止模型反复记录同一件事把库撑爆；
//! 3. **拒绝敏感形态**——密码、令牌、私钥、云厂商密钥等一律拒绝落库，
//!    记忆是给模型看的参考，不是凭据仓库；
//! 4. **导出必须过 schema 校验**——导出 JSON 先自检再返回，避免把结构
//!    损坏的数据交给外部工具；
//! 5. **M5 只加列不改旧列**——新增类型、置信度、证据来源与软删除列，
//!    旧数据按默认值补齐；删除是打墓碑而不是物理删除，30 天内可恢复。

mod distill;
mod scoring;
mod types;

use std::collections::HashSet;

use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};

pub use self::distill::{
    DistilledMemory, MAX_AUTO_ENTRIES, MAX_DISTILLED_ENTRIES, MAX_INJECTED_MEMORY,
    parse_distilled_candidates, render_for_prompt,
};
pub(crate) use self::scoring::query_tokens;
use self::scoring::*;
pub use self::scoring::{find_sensitive, validate_export};
pub use self::types::*;

/// 记忆库读写入口；只持有连接池，可安全跨任务克隆。
#[derive(Debug, Clone)]
pub struct MemoryStore {
    /// teamserver 的共享 SQLite 连接池。
    pool: SqlitePool,
}

impl MemoryStore {
    /// 用现有连接池构造；迁移由 [`smartlink_database::Database`] 统一执行。
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 写入一条记忆；同作用域同标题（归一化后）改为更新。
    ///
    /// `scope_key` 由调用方给出：run 传 run_id，agent 传 agent_id，
    /// engagement v1 固定传 `"default"`。
    ///
    /// 只关心落库结果的调用用这个入口；需要「疑似重复」提示时用
    /// [`Self::write_with_hint`]。
    ///
    /// # Errors
    ///
    /// 标题/正文为空、命中敏感形态或 SQLite 写入失败时返回中文原因。
    pub async fn write(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        agent_id: &str,
        entry: &NewMemory,
        source: MemorySource,
        trust: MemoryTrust,
    ) -> Result<MemoryEntry, String> {
        self.write_with_hint(scope, scope_key, agent_id, entry, source, trust)
            .await
            .map(|outcome| outcome.entry)
    }

    /// 写入一条记忆，并把「疑似重复」提示一并返回。
    ///
    /// 去重分两层：
    /// 1. 归一化标题相同（仅大小写 / 空白 / 句尾标点不同）直接合并进旧行，
    ///    这是同一句话的不同写法，不算新条目；
    /// 2. 同类型且文本相似度超过 [`MERGE_HINT_THRESHOLD`] 时**只提示不合并**——
    ///    两条措辞接近但结论可能相反的记录必须由操作员判断，自动合并会悄悄丢结论。
    ///
    /// # Errors
    ///
    /// 与 [`Self::write`] 相同。
    pub async fn write_with_hint(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        agent_id: &str,
        entry: &NewMemory,
        source: MemorySource,
        trust: MemoryTrust,
    ) -> Result<MemoryWriteOutcome, String> {
        let title = truncate_chars(entry.title.trim(), MAX_MEMORY_TITLE_CHARS);
        let content = truncate_chars(entry.content.trim(), MAX_MEMORY_CONTENT_CHARS);
        if title.is_empty() {
            return Err("记忆标题不能为空".to_owned());
        }
        if content.is_empty() {
            return Err(format!("记忆 `{title}` 的正文不能为空"));
        }
        // 标题与正文一起检查：敏感串放在标题里同样不允许。
        let probe = format!("{title}\n{content}");
        if let Some(label) = find_sensitive(&probe) {
            return Err(format!("记忆内容疑似包含敏感信息（{label}），已拒绝写入"));
        }

        // 类型、置信度、证据来源在这里统一归一化：入口宽松、落库严格，旧调用不用改。
        let kind = normalize_kind(&entry.kind);
        let confidence = normalize_confidence(entry.confidence);
        let provenance = truncate_chars(entry.provenance.trim(), MAX_MEMORY_PROVENANCE_CHARS);
        let source_run_id = truncate_chars(entry.source_run_id.trim(), MAX_MEMORY_SCOPE_KEY_CHARS);

        let now = now_ms();
        let expires_at = expiry_for(scope, now);
        let scope_key = scope_key.trim();
        if scope_key.is_empty() {
            return Err("记忆作用域键不能为空".to_owned());
        }

        // 查重只看「当前有效」条目：墓碑保留 30 天，被取代的旧版本留作历史。
        // 两者都不参与覆盖判定，否则「删掉又写回」会把旧内容悄悄复活。
        let existing: Option<(i64, String, String, String, f64, String)> = sqlx::query(
            "SELECT id, title, content, kind, confidence, provenance FROM ts_ai_memory \
             WHERE scope = ? AND scope_key = ? AND title = ? \
               AND deleted_at = 0 AND superseded_by IS NULL AND archived_at = 0 LIMIT 1",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(&title)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| error.to_string())?
        .map(|row| {
            Ok::<_, sqlx::Error>((
                row.try_get::<i64, _>("id")?,
                row.try_get::<String, _>("title")?,
                row.try_get::<String, _>("content")?,
                row.try_get::<String, _>("kind")?,
                row.try_get::<f64, _>("confidence")?,
                row.try_get::<String, _>("provenance")?,
            ))
        })
        .transpose()
        .map_err(|error| error.to_string())?;

        // 精确标题没命中时按归一化键兜底：只差大小写 / 空白 / 句尾标点的
        // 「同一句话」不算新条目，合并到旧行，避免库里堆两条近义记录。
        let existing = match existing {
            Some(row) => Some(row),
            None => {
                let key = normalize_title_key(&title);
                self.list_upto(scope, scope_key, MAX_MEMORY_ENTRIES_PER_PROJECT)
                    .await?
                    .into_iter()
                    .find(|candidate| normalize_title_key(&candidate.title) == key)
                    .map(|candidate| {
                        (
                            candidate.id,
                            candidate.title,
                            candidate.content,
                            candidate.kind,
                            candidate.confidence,
                            candidate.provenance,
                        )
                    })
            }
        };

        // 只有新建整行才可能是「同一件事换了个说法」；合并与重写天然不是重复。
        let mut created_new_row = false;
        let id = if let Some((
            old_id,
            old_title,
            old_content,
            old_kind,
            old_confidence,
            old_provenance,
        )) = existing
        {
            if old_title != title {
                // 归一化键相同但写法不同：认定是同一条语义，原地换标题覆盖，
                // 不建历史版本——否则每次改个标点都会留下一条空版本。
                sqlx::query(
                    "UPDATE ts_ai_memory SET title = ?, content = ?, kind = ?, \
                     confidence = ?, provenance = ?, agent_id = ?, source = ?, trust = ?, \
                     source_run_id = ?, updated_at = ?, expires_at = ? WHERE id = ?",
                )
                .bind(&title)
                .bind(&content)
                .bind(kind)
                .bind(confidence)
                .bind(&provenance)
                .bind(agent_id)
                .bind(source.as_str())
                .bind(trust.as_str())
                .bind(&source_run_id)
                .bind(now)
                .bind(expires_at)
                .bind(old_id)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
                old_id
            } else if old_content == content
                && old_kind == kind
                && (old_confidence - confidence).abs() < f64::EPSILON
                && old_provenance == provenance
            {
                // 判断「同值重写」：内容与结论性字段都没变时，只刷新元数据，
                // 避免每次重复上报都制造一个空版本。
                sqlx::query(
                    "UPDATE ts_ai_memory SET agent_id = ?, source = ?, trust = ?, \
                     source_run_id = ?, updated_at = ?, expires_at = ? WHERE id = ?",
                )
                .bind(agent_id)
                .bind(source.as_str())
                .bind(trust.as_str())
                .bind(&source_run_id)
                .bind(now)
                .bind(expires_at)
                .bind(old_id)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
                old_id
            } else {
                // 正文或结论性字段变了：旧值原地标 superseded_by，新值另起一行。
                // 这样检索默认只看到新值，历史链仍可按标题查回。
                let result = sqlx::query(
                    "INSERT INTO ts_ai_memory \
                     (scope, scope_key, agent_id, title, content, source, trust, \
                      kind, confidence, provenance, source_run_id, \
                      created_at, updated_at, expires_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(scope.as_str())
                .bind(scope_key)
                .bind(agent_id)
                .bind(&title)
                .bind(&content)
                .bind(source.as_str())
                .bind(trust.as_str())
                .bind(kind)
                .bind(confidence)
                .bind(&provenance)
                .bind(&source_run_id)
                .bind(now)
                .bind(now)
                .bind(expires_at)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
                let new_id = result.last_insert_rowid();
                sqlx::query("UPDATE ts_ai_memory SET superseded_by = ? WHERE id = ?")
                    .bind(new_id)
                    .bind(old_id)
                    .execute(&self.pool)
                    .await
                    .map_err(|error| error.to_string())?;
                new_id
            }
        } else {
            let result = sqlx::query(
                "INSERT INTO ts_ai_memory \
                 (scope, scope_key, agent_id, title, content, source, trust, \
                  kind, confidence, provenance, source_run_id, \
                  created_at, updated_at, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(scope.as_str())
            .bind(scope_key)
            .bind(agent_id)
            .bind(&title)
            .bind(&content)
            .bind(source.as_str())
            .bind(trust.as_str())
            .bind(kind)
            .bind(confidence)
            .bind(&provenance)
            .bind(&source_run_id)
            .bind(now)
            .bind(now)
            .bind(expires_at)
            .execute(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
            created_new_row = true;
            result.last_insert_rowid()
        };

        // 统一归档：单个作用域超过容量上限时，把最该淘汰的活条目标记为归档。
        self.enforce_scope_cap(scope, scope_key, id).await?;
        let saved = self.load_by_id(id).await?.ok_or_else(|| "记忆写入后回查失败".to_owned())?;
        let merge_hint = if created_new_row {
            self.find_merge_hint(scope, scope_key, &saved).await?
        } else {
            None
        };
        Ok(MemoryWriteOutcome { entry: saved, merge_hint })
    }

    /// 在作用域内找与新条目最相似的同类条目，超过阈值时返回提示。
    ///
    /// 只返回最相似的一条：提示的目的是让操作员核对，不是自动合并。
    async fn find_merge_hint(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        saved: &MemoryEntry,
    ) -> Result<Option<MergeHint>, String> {
        let text = format!("{}\n{}", saved.title, saved.content);
        let mut best: Option<MergeHint> = None;
        for candidate in self.list_upto(scope, scope_key, MAX_MEMORY_ENTRIES_PER_PROJECT).await? {
            // 类型不同直接跳过：事实与流程即使文字接近也不是一回事。
            if candidate.id == saved.id || candidate.kind != saved.kind {
                continue;
            }
            let similarity =
                text_similarity(&text, &format!("{}\n{}", candidate.title, candidate.content));
            if similarity <= MERGE_HINT_THRESHOLD {
                continue;
            }
            if best.as_ref().is_none_or(|hint| similarity > hint.similarity) {
                best = Some(MergeHint { id: candidate.id, title: candidate.title, similarity });
            }
        }
        Ok(best)
    }

    /// 按相关度检索当前作用域内的记忆。
    ///
    /// 没有命中就返回空表，绝不回退成“最近记忆”，避免不相关条目带偏上下文。
    ///
    /// # Errors
    ///
    /// SQLite 查询失败时返回中文原因。
    pub async fn search(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, String> {
        let tokens = query_tokens(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.list_upto(scope, scope_key, MAX_MEMORY_ENTRIES_PER_PROJECT).await?;
        let now = now_ms();
        let mut scored: Vec<(f64, MemoryEntry)> = all
            .into_iter()
            .filter_map(|entry| {
                let similarity = score_entry(&entry, &tokens);
                if similarity <= 0.0 {
                    return None;
                }
                Some((ranking_score(&entry, similarity, now), entry))
            })
            .collect();
        // 先按综合分降序；分相同时保留“更新更晚、id 更大”的稳定次序，
        // 让同一批命中在多次检索之间结果可复现。
        scored.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then(right.1.updated_at.cmp(&left.1.updated_at))
                .then(right.1.id.cmp(&left.1.id))
        });
        let mut selected: Vec<MemoryEntry> =
            scored.into_iter().take(clamp_list_limit(limit)).map(|(_, entry)| entry).collect();
        self.touch_hits(&mut selected, now).await;
        Ok(selected)
    }

    /// 刷新本次检索命中条目的 `last_hit_at`。
    ///
    /// 只更新已经返回给调用方的条目，避免把一次宽泛查询的全部候选都标成
    /// “用过”。统计失败只告警、不影响检索结果：引用计数是观测数据，
    /// 不能阻断记忆注入。
    async fn touch_hits(&self, entries: &mut [MemoryEntry], now: i64) {
        if entries.is_empty() {
            return;
        }
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new("UPDATE ts_ai_memory SET last_hit_at = ");
        builder.push_bind(now).push(" WHERE id IN (");
        {
            let mut separated = builder.separated(", ");
            for entry in entries.iter() {
                separated.push_bind(entry.id);
            }
        }
        builder.push(")");
        match builder.build().execute(&self.pool).await {
            Ok(_) => {
                for entry in entries.iter_mut() {
                    entry.last_hit_at = now;
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    count = entries.len(),
                    "记忆命中时间更新失败，本次检索继续"
                );
            }
        }
    }

    /// 列出当前作用域内未过期、未归档的记忆，按更新时间倒序。
    ///
    /// # Errors
    ///
    /// SQLite 查询失败时返回中文原因。
    pub async fn list(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, String> {
        let limit = i64::try_from(clamp_list_limit(limit)).unwrap_or(i64::MAX);
        self.list_upto(scope, scope_key, limit).await
    }

    /// 按给定条数上限读取作用域内的活条目，按更新时间倒序。
    ///
    /// 与 [`Self::list`] 的区别只有两点：条数不收敛到接口上限，且供导出、
    /// 检索、去重兜底共用。`archived_at = 0` 是这里统一的可见性过滤。
    async fn list_upto(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        limit: i64,
    ) -> Result<Vec<MemoryEntry>, String> {
        let rows = sqlx::query(
            "SELECT * FROM ts_ai_memory \
             WHERE scope = ? AND scope_key = ? \
               AND deleted_at = 0 AND superseded_by IS NULL AND archived_at = 0 \
               AND (expires_at = 0 OR expires_at > ?) \
             ORDER BY updated_at DESC, id DESC LIMIT ?",
        )
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(now_ms())
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        rows.iter()
            .map(entry_from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// 查一条记忆的完整历史链：含被取代的旧版本、已软删除与已归档的版本。
    ///
    /// 按 id 倒序返回（最新的在前）。只看同一作用域同一标题，不跨作用域串数据；
    /// 调用方拿 `superseded_by` 就能把链串起来：最后一条的该字段为 `NULL`。
    ///
    /// # Errors
    ///
    /// 标题为空或 SQLite 查询失败时返回中文原因。
    pub async fn history(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        title: &str,
        limit: usize,
    ) -> Result<Vec<MemoryEntry>, String> {
        let title = truncate_chars(title.trim(), MAX_MEMORY_TITLE_CHARS);
        if title.is_empty() {
            return Err("记忆标题不能为空".to_owned());
        }
        let limit = i64::try_from(clamp_list_limit(limit)).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT * FROM ts_ai_memory \
             WHERE scope = ? AND scope_key = ? AND title = ? \
             ORDER BY id DESC LIMIT ?",
        )
        .bind(scope.as_str())
        .bind(scope_key.trim())
        .bind(&title)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        rows.iter()
            .map(entry_from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// 软删除当前作用域内的一条记忆；返回是否真的标记成功。
    ///
    /// 只打墓碑（`deleted_at`），30 天内可用 [`Self::restore`] 找回；
    /// 带上 `scope` / `scope_key` 条件，防止跨作用域误删。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn delete(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        id: i64,
    ) -> Result<bool, String> {
        let result = sqlx::query(
            "UPDATE ts_ai_memory SET deleted_at = ? \
             WHERE id = ? AND scope = ? AND scope_key = ? AND deleted_at = 0",
        )
        .bind(now_ms())
        .bind(id)
        .bind(scope.as_str())
        .bind(scope_key)
        .execute(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        Ok(result.rows_affected() > 0)
    }

    /// 恢复 30 天内软删除的一条记忆；超过保留窗口返回 `false`。
    ///
    /// 恢复清 `deleted_at`，同时清 `archived_at`：操作员显式恢复的条目必须
    /// 重新可见，不能恢复完还因归档标记继续藏在列表外。更新时间保持原样。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn restore(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        id: i64,
    ) -> Result<bool, String> {
        let cutoff = now_ms().saturating_sub(SOFT_DELETE_RETENTION_MS);
        let result = sqlx::query(
            "UPDATE ts_ai_memory SET deleted_at = 0, archived_at = 0 \
             WHERE id = ? AND scope = ? AND scope_key = ? \
               AND deleted_at <> 0 AND deleted_at >= ?",
        )
        .bind(id)
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(cutoff)
        .execute(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        Ok(result.rows_affected() > 0)
    }

    /// 清空一个作用域；run 结束时清理本 run 的记忆。
    ///
    /// 与 [`Self::delete`] 一样只打墓碑，30 天内可恢复；物理清理由
    /// [`Self::purge_expired`] 统一做。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn clear(&self, scope: MemoryScope, scope_key: &str) -> Result<u64, String> {
        let result = sqlx::query(
            "UPDATE ts_ai_memory SET deleted_at = ? \
             WHERE scope = ? AND scope_key = ? AND deleted_at = 0",
        )
        .bind(now_ms())
        .bind(scope.as_str())
        .bind(scope_key)
        .execute(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        Ok(result.rows_affected())
    }

    /// 清理已过期记忆与超过保留窗口的墓碑；返回删除条数。
    ///
    /// 两段删除合并成一次计数：调用方只关心总回收量。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn purge_expired(&self) -> Result<u64, String> {
        let now = now_ms();
        let expired =
            sqlx::query("DELETE FROM ts_ai_memory WHERE expires_at <> 0 AND expires_at <= ?")
                .bind(now)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
        let cutoff = now.saturating_sub(SOFT_DELETE_RETENTION_MS);
        let tombstones =
            sqlx::query("DELETE FROM ts_ai_memory WHERE deleted_at <> 0 AND deleted_at <= ?")
                .bind(cutoff)
                .execute(&self.pool)
                .await
                .map_err(|error| error.to_string())?;
        Ok(expired.rows_affected() + tombstones.rows_affected())
    }

    /// 导出一个作用域的全部记忆，返回前先过 schema 自检。
    ///
    /// # Errors
    ///
    /// 查询失败或导出结构自检不通过时返回中文原因。
    pub async fn export(&self, scope: MemoryScope, scope_key: &str) -> Result<Value, String> {
        let entries = self.list_upto(scope, scope_key, MAX_MEMORY_ENTRIES_PER_PROJECT).await?;
        let payload = json!({
            "version": MEMORY_EXPORT_VERSION,
            "exported_at": now_ms(),
            "scope": scope.as_str(),
            "scope_key": scope_key,
            "entries": entries,
        });
        validate_export(&payload)?;
        Ok(payload)
    }

    /// 按主键回查一条记忆。
    async fn load_by_id(&self, id: i64) -> Result<Option<MemoryEntry>, String> {
        let row = sqlx::query("SELECT * FROM ts_ai_memory WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|error| error.to_string())?;
        row.as_ref().map(entry_from_row).transpose().map_err(|error| error.to_string())
    }

    /// 把旧知识表 `ts_ai_knowledge` 一次性迁进记忆的 `global` 作用域。
    ///
    /// 迁移口径：同一作用域内「标题 + 正文」完全相同视为同一条。记忆表没有
    /// `content_hash` 列，正文精确相等是哈希的严格超集——哈希相同正文必相同，
    /// 反过来不会误合并，所以不需要再补列。
    ///
    /// 旧表只读：迁移完成后运行期不再读 `ts_ai_knowledge`，但原表保留不删，
    /// 出问题可以回查。函数幂等，重复调用只会返回 0。直接走 INSERT 而不是
    /// [`Self::write`]，是因为历史知识不该被敏感词扫描拦下（迁进来的东西
    /// 已经是操作员当初确认过的），也不该触发 supersede 分叉打乱历史链。
    ///
    /// # Errors
    ///
    /// SQLite 读写失败时返回错误；旧表不存在按 0 条处理（全新库没有历史数据）。
    pub async fn import_legacy_knowledge(&self) -> Result<usize, sqlx::Error> {
        /// 旧表缺失时的报错片段；据此把「没有历史数据」和真故障区分开。
        const NO_SUCH_TABLE: &str = "no such table";
        /// 迁移落点固定为 global 的默认键，与工具层 `GLOBAL_SCOPE_KEY` 同值。
        const LEGACY_SCOPE_KEY: &str = "default";
        /// 迁移条目的证据说明，便于在列表里一眼认出是历史导入而非新蒸馏。
        const LEGACY_PROVENANCE: &str = "legacy knowledge import";

        let mut tx = self.pool.begin().await?;
        let rows = match sqlx::query(
            "SELECT kind, title, content, created_at, updated_at \
             FROM ts_ai_knowledge ORDER BY id",
        )
        .fetch_all(&mut *tx)
        .await
        {
            Ok(rows) => rows,
            // 旧库没跑过知识表迁移时这里必然报缺表，等价于没有可迁数据。
            Err(error) if error.to_string().contains(NO_SUCH_TABLE) => return Ok(0),
            Err(error) => return Err(error),
        };

        let now = now_ms();
        let mut imported = 0usize;
        // 旧表自身也可能有同标题同正文的重复行（历史手工导入留下的），
        // 批内先去重，避免一次迁移写进两条。
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for row in rows {
            let raw_title: String = row.try_get("title")?;
            let raw_content: String = row.try_get("content")?;
            let title = truncate_chars(raw_title.trim(), MAX_MEMORY_TITLE_CHARS);
            if title.is_empty() {
                continue;
            }
            let content = truncate_chars(raw_content.trim(), MAX_MEMORY_CONTENT_CHARS);
            if !seen.insert((title.clone(), content.clone())) {
                continue;
            }
            let exists: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM ts_ai_memory \
                 WHERE scope = ? AND scope_key = ? AND title = ? AND content = ? LIMIT 1",
            )
            .bind(MemoryScope::Global.as_str())
            .bind(LEGACY_SCOPE_KEY)
            .bind(&title)
            .bind(&content)
            .fetch_optional(&mut *tx)
            .await?;
            if exists.is_some() {
                continue;
            }
            // 知识表的 environment 等其它类型在记忆侧没有对应语义，统一按
            // 事实落库；procedure / fact 语义一一对应，照搬。
            let raw_kind: String = row.try_get("kind")?;
            let kind = match raw_kind.trim().to_ascii_lowercase().as_str() {
                "procedure" => "procedure",
                "fact" => DEFAULT_MEMORY_KIND,
                _ => DEFAULT_MEMORY_KIND,
            };
            let created_at: i64 = row.try_get("created_at")?;
            let updated_at: i64 = row.try_get("updated_at")?;
            let created_at = if created_at > 0 { created_at } else { now };
            let updated_at = if updated_at > 0 { updated_at } else { created_at };
            sqlx::query(
                "INSERT INTO ts_ai_memory \
                     (scope, scope_key, agent_id, title, content, source, trust, \
                      created_at, updated_at, expires_at, kind, confidence, \
                      provenance, source_run_id) \
                 VALUES (?, ?, '', ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, '')",
            )
            .bind(MemoryScope::Global.as_str())
            .bind(LEGACY_SCOPE_KEY)
            .bind(&title)
            .bind(&content)
            .bind(MemorySource::Distill.as_str())
            .bind(MemoryTrust::Untrusted.as_str())
            .bind(created_at)
            .bind(updated_at)
            .bind(kind)
            .bind(DEFAULT_MEMORY_CONFIDENCE)
            .bind(LEGACY_PROVENANCE)
            .execute(&mut *tx)
            .await?;
            imported += 1;
        }
        tx.commit().await?;
        if imported > 0 {
            tracing::info!(imported, "旧知识表已迁入记忆 global 作用域");
        }
        Ok(imported)
    }

    /// 按「作用域 + 标题」软删除一条记忆，返回被遗忘的条目。
    ///
    /// 标题匹配复用写入去重那套 [`normalize_title_key`]，保证「写入时算同一条」
    /// 和「遗忘时算同一条」是同一规则：大小写、空白、句尾标点都不影响。
    ///
    /// # Errors
    ///
    /// 标题为空或 SQLite 读写失败时返回中文原因。
    pub async fn forget_by_title(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        title: &str,
    ) -> Result<Option<MemoryEntry>, String> {
        let target = normalize_title_key(title);
        if target.is_empty() {
            return Err("记忆标题不能为空".to_owned());
        }
        let entries = self.list_upto(scope, scope_key, MAX_MEMORY_ENTRIES_PER_PROJECT).await?;
        let Some(entry) =
            entries.into_iter().find(|entry| normalize_title_key(&entry.title) == target)
        else {
            return Ok(None);
        };
        if self.delete(scope, scope_key, entry.id).await? { Ok(Some(entry)) } else { Ok(None) }
    }

    /// 供外部写入路径（知识蒸馏）在事务提交后收敛一次容量。
    ///
    /// 外部路径没有「本轮刚写入的 keep_id」可豁免，统一传 0；归档规则与
    /// 工具写入完全一致，避免两套容量策略互相打架。
    ///
    /// # Errors
    ///
    /// SQLite 写入失败时返回中文原因。
    pub async fn enforce_capacity(
        &self,
        scope: MemoryScope,
        scope_key: &str,
    ) -> Result<(), String> {
        self.enforce_scope_cap(scope, scope_key, 0).await
    }

    /// 单个作用域超出容量上限时，把最该淘汰的活条目打上归档时间。
    ///
    /// 实现方式：按「保留优先级」倒序排列（`last_hit_at` 越新越靠前、同新比
    /// 置信度、再同比更新时间，最后比 id 保证结果可复现），跳过前 N 条保留，
    /// 其余全部归档；等价于优先淘汰最久未命中、置信度最低的条目。
    ///
    /// `keep_id` 是本次刚写入的条目，本轮永不参与淘汰：否则一条低置信度的
    /// 新记忆可能刚写完就被自己挤进归档，调用方会立刻看不到它。
    ///
    /// 归档只写 `archived_at`，不物理删除，也不进软删除墓碑队列——恢复窗口
    /// 是给人为删除用的，容量归档需要长期可回查。
    async fn enforce_scope_cap(
        &self,
        scope: MemoryScope,
        scope_key: &str,
        keep_id: i64,
    ) -> Result<(), String> {
        let archived_at = now_ms();
        let result = sqlx::query(
            "UPDATE ts_ai_memory SET archived_at = ? WHERE id IN ( \
                 SELECT id FROM ts_ai_memory \
                 WHERE scope = ? AND scope_key = ? \
                   AND deleted_at = 0 AND superseded_by IS NULL AND archived_at = 0 \
                   AND id <> ? \
                 ORDER BY last_hit_at DESC, confidence DESC, updated_at DESC, id DESC \
                 LIMIT -1 OFFSET ? \
             )",
        )
        .bind(archived_at)
        .bind(scope.as_str())
        .bind(scope_key)
        .bind(keep_id)
        // 候选集已排除刚写入的 keep_id，故跳过的保留条数要减一，否则永远差一条不归档。
        .bind(MAX_MEMORY_ENTRIES_PER_PROJECT.saturating_sub(1))
        .execute(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        if result.rows_affected() > 0 {
            tracing::info!(
                scope = scope.as_str(),
                scope_key,
                archived = result.rows_affected(),
                "记忆超出容量上限，已归档最久未命中与低置信度条目"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
