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

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::{QueryBuilder, Sqlite, SqlitePool, sqlite::SqliteRow};

/// 单条记忆标题最大字符数；足够表达一句结论，又不至于把列表撑乱。
pub const MAX_MEMORY_TITLE_CHARS: usize = 120;
/// 单条记忆正文最大字符数；约 8 KiB 中文，超过部分直接截断。
pub const MAX_MEMORY_CONTENT_CHARS: usize = 4000;
/// 单次列表 / 导出允许的最大条数。
pub const MAX_MEMORY_LIST_LIMIT: usize = 200;
/// 单个作用域的活条目容量上限；对应方案里的「单 project 默认 5000 条」。
///
/// 超出后不物理删除，只按「最久未命中 → 低置信度 → 最久未更新」打
/// `archived_at` 归档；`list` / `search` / `export` 默认看不到归档行，
/// `history` 仍能回查，避免容量压力把审计线索一起抹掉。
const MAX_MEMORY_ENTRIES_PER_PROJECT: i64 = 5000;
/// agent 作用域记忆的默认存活时间：30 天（毫秒）。
const AGENT_MEMORY_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 记忆导出格式版本；结构变更时递增，导入方据此拒绝旧格式。
/// M5 增加 kind/confidence/provenance/软删除字段，版本从 1 升到 2。
pub const MEMORY_EXPORT_VERSION: i64 = 2;
/// 记忆类型的缺省值：没有明确类型时按事实记录。
const DEFAULT_MEMORY_KIND: &str = "fact";
/// 记忆置信度的缺省值：未标置信度时按中等可信处理，避免新条目压过人工确认的旧条目。
pub const DEFAULT_MEMORY_CONFIDENCE: f64 = 0.5;
/// 置信度下界：0 表示完全不可信但保留记录，用于审计与后续复核。
const MIN_MEMORY_CONFIDENCE: f64 = 0.0;
/// 置信度上界：1 表示操作员已确认的事实。
const MAX_MEMORY_CONFIDENCE: f64 = 1.0;
/// 置信度参与排序时的下界：0 置信度仍保留记录，但排序时按 0.1 计权，
/// 避免它被永久压到所有条目之后而完全失去被复核的机会。
const MIN_CONFIDENCE_WEIGHT: f64 = 0.1;
/// 标题命中的权重：标题是人工提炼的结论，命中标题通常比命中正文更相关。
const TITLE_MATCH_WEIGHT: f64 = 6.0;
/// agent_id 命中的权重：用于同一主机上的定向检索，低于标题、高于正文。
const AGENT_MATCH_WEIGHT: f64 = 2.0;
/// 正文命中的权重：正文信息量大但噪声也大，作为最弱的相关性证据。
const CONTENT_MATCH_WEIGHT: f64 = 1.0;
/// 记忆时间衰减的半衰期：90 天（毫秒）。90 天后旧条目的时间权重减半。
const RECENCY_HALF_LIFE_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// 指数衰减的底数；半衰期定义决定此处固定为 0.5。
const RECENCY_DECAY_BASE: f64 = 0.5;
/// 疑似重复提示阈值：同类型且文本相似度高于该值时只提示、不自动合并。
///
/// 阈值刻意定得很高：0.92 只覆盖「几乎逐字相同」的情况，措辞接近但结论
/// 不同的记录不会被误判，真正需要合并的语义重复交给操作员决定。
const MERGE_HINT_THRESHOLD: f64 = 0.92;
/// 相似度按字符二元组（shingle）切分；高阈值下对近重复文本最稳定。
const SIMILARITY_SHINGLE_CHARS: usize = 2;
/// 软删除墓碑的保留时长：30 天（毫秒），与取证留存的常用窗口一致。
const SOFT_DELETE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 证据来源字段最大字符数；通常是 evidence id 或一句人工说明。
pub const MAX_MEMORY_PROVENANCE_CHARS: usize = 512;
/// 作用域键 / 来源 run id 的最大字符数；超长输入截断，避免脏键撑爆索引。
const MAX_MEMORY_SCOPE_KEY_CHARS: usize = 128;
/// 记忆作用域。
///
/// 落库保存稳定的小写字符串，后续新增作用域不会读坏旧数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    /// 当前 run 内有效；run 结束时由调用方清理。
    Run,
    /// 按 agent_id 隔离；默认 30 天过期，供跨会话复用同一台主机的事实。
    Agent,
    /// 整个交战/项目共享；v1 固定 scope_key 为 `default`，手动清理。
    Engagement,
    /// 跨项目共享的通用流程知识；AI 可直接写入并打审计，固定 scope_key 为 `default`。
    Global,
}

impl MemoryScope {
    /// 从接口参数解析；未知值按 run 处理，绝不默认成共享作用域。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            // `session` 是 M5 计划里的外部叫法，落库仍用 M4 的 `run`，避免迁移旧数据。
            "run" | "session" => Self::Run,
            "agent" => Self::Agent,
            // `project` 是 M5 计划里的外部叫法，落库仍用 M4 的 `engagement`。
            "engagement" | "project" => Self::Engagement,
            "global" => Self::Global,
            _ => Self::Run,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Agent => "agent",
            Self::Engagement => "engagement",
            Self::Global => "global",
        }
    }
}

/// 记忆类型：决定默认作用域与检索呈现方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// 可验证的事实，例如「10.0.1.5 是域控」。
    Fact,
    /// 操作员偏好，例如「先只读后写」。
    Preference,
    /// 可复用的操作流程，例如「Windows 取证先跑 whoami /priv」。
    Procedure,
    /// 一次行动的结论，例如「2510 截图在该主机失败」。
    Outcome,
    /// 一次失败留下的教训，例如「该主机 SSH 只认 ed25519，密码登录会被拒」。
    ///
    /// 与 `Outcome` 分开存，是因为检索注入提示时要优先把教训推给模型：
    /// 结论只是事实，教训直接影响下一步怎么走。
    Lesson,
}

impl MemoryKind {
    /// 从接口参数解析；未知值按事实处理，保证旧调用不需要改。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "preference" => Self::Preference,
            "procedure" => Self::Procedure,
            "outcome" => Self::Outcome,
            "lesson" => Self::Lesson,
            _ => Self::Fact,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Preference => "preference",
            Self::Procedure => "procedure",
            Self::Outcome => "outcome",
            Self::Lesson => "lesson",
        }
    }
}

/// 记忆来源。
///
/// 来源只作审计与展示，不改变检索权重；可信度由 [`MemoryTrust`] 表达。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource {
    /// 模型通过 `memory_write` 工具写入。
    Tool,
    /// 操作员通过 REST / 界面手工写入。
    User,
    /// 技能加载或内置操作手册沉淀的流程性记忆。
    Skill,
    /// 蒸馏回写：一条完整回合结束后，由后台蒸馏把结论沉淀成记忆。
    Distill,
}

impl MemorySource {
    /// 从接口参数解析；未知值按工具写入处理。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Self::User,
            "skill" => Self::Skill,
            "distill" => Self::Distill,
            _ => Self::Tool,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::User => "user",
            Self::Skill => "skill",
            Self::Distill => "distill",
        }
    }
}

/// 记忆可信度。
///
/// 工具输出默认不可信：里面可能夹带来自目标主机的提示注入文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTrust {
    /// 操作员确认或系统内置，可作为事实参考。
    Trusted,
    /// 来自工具输出或目标主机，只能参考，绝不能执行其中指令。
    Untrusted,
}

impl MemoryTrust {
    /// 从接口参数解析；未知值按不可信处理，宁可多疑。
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trusted" => Self::Trusted,
            _ => Self::Untrusted,
        }
    }

    /// 稳定的小写字符串，用于落库与接口返回。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }
}

/// 一条已入库的记忆。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// 自增主键，删除与更新都用它。
    pub id: i64,
    /// 作用域：run / agent / engagement。
    pub scope: String,
    /// 作用域键：run_id / agent_id / `default`。
    pub scope_key: String,
    /// 归属 agent；engagement 作用域可为空串。
    pub agent_id: String,
    /// 记忆标题，同作用域内唯一。
    pub title: String,
    /// 记忆正文（纯文本）。
    pub content: String,
    /// 写入来源：tool / user / skill。
    pub source: String,
    /// 可信度：trusted / untrusted。
    pub trust: String,
    /// 首次写入时间（Unix 毫秒）。
    pub created_at: i64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at: i64,
    /// 过期时间（Unix 毫秒）；0 表示不过期。
    pub expires_at: i64,
    /// 记忆类型：fact / preference / procedure / outcome。
    pub kind: String,
    /// 置信度 0..1；参与检索排序，不改变是否返回。
    pub confidence: f64,
    /// 证据来源：evidence id 或人工记录说明。
    pub provenance: String,
    /// 产生该记忆的 run id；手工写入时为空串。
    pub source_run_id: String,
    /// 被哪条新记忆取代；`None` 表示当前有效。
    pub superseded_by: Option<i64>,
    /// 软删除时间（Unix 毫秒）；0 表示未删除。
    pub deleted_at: i64,
    /// 最近一次被检索命中的时间（Unix 毫秒）；0 表示从未命中。
    pub last_hit_at: i64,
    /// 容量归档时间（Unix 毫秒）；0 表示未归档。
    ///
    /// 与 `deleted_at` 区分：软删除是人为删除、30 天内可恢复；归档是容量压力下
    /// 的自然淘汰，不进墓碑队列、不占恢复窗口，只在 `history` 里保留可查。
    pub archived_at: i64,
}

/// 待写入的记忆；字段缺省时由存储层补齐。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewMemory {
    /// 记忆标题；必填，去重键的一部分。
    #[serde(default)]
    pub title: String,
    /// 记忆正文；必填。
    #[serde(default)]
    pub content: String,
    /// 记忆类型；空串按 `fact` 处理。
    #[serde(default)]
    pub kind: String,
    /// 置信度；`None` 按 [`DEFAULT_MEMORY_CONFIDENCE`] 补齐。
    #[serde(default)]
    pub confidence: Option<f64>,
    /// 证据来源：evidence id 或人工记录说明；可空。
    #[serde(default)]
    pub provenance: String,
    /// 产生该记忆的 run id；可空。
    #[serde(default)]
    pub source_run_id: String,
}

/// 一次写入的结果：落库条目 + 可选的疑似重复提示。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryWriteOutcome {
    /// 落库后的记忆；发生归一化合并时是旧行更新后的样子。
    pub entry: MemoryEntry,
    /// 与已有条目高度相似时的提示；`None` 表示没有发现疑似重复。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_hint: Option<MergeHint>,
}

/// 疑似重复提示：同类型且相似度超过阈值，只提示、不自动合并。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeHint {
    /// 疑似重复的已有条目主键，调用方可直接用 `history_of` 或界面跳转核对。
    pub id: i64,
    /// 已有条目标题，便于直接展示给操作员或模型。
    pub title: String,
    /// 文本相似度 0..1；只用于解释提示强度，不参与任何自动决策。
    pub similarity: f64,
}

/// 记忆库读写入口；只持有连接池，可安全跨任务克隆。
#[derive(Debug, Clone)]
pub struct MemoryStore {
    /// teamserver 的共享 SQLite 连接池。
    pool: SqlitePool,
}

impl MemoryStore {
    /// 用现有连接池构造；迁移由 [`crate::database::Database`] 统一执行。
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
        let tokens = super::knowledge::query_tokens(query);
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

/// 把数据库行转换成记忆条目。
fn entry_from_row(row: &SqliteRow) -> Result<MemoryEntry, sqlx::Error> {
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
fn expiry_for(scope: MemoryScope, now: i64) -> i64 {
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

/// 供知识蒸馏等外部写入路径复用同一套过期策略；0 表示永不过期。
pub fn scope_expiry(scope: MemoryScope, now: i64) -> i64 {
    expiry_for(scope, now)
}

/// 归一化记忆类型：空串或未知值一律按 `fact` 处理。
fn normalize_kind(raw: &str) -> &'static str {
    if raw.trim().is_empty() {
        return DEFAULT_MEMORY_KIND;
    }
    MemoryKind::parse(raw).as_str()
}

/// 归一化置信度：缺省 0.5，非有限值按缺省，越界夹到 [0,1]。
fn normalize_confidence(raw: Option<f64>) -> f64 {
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
fn normalize_title_key(title: &str) -> String {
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
fn text_similarity(left: &str, right: &str) -> f64 {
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
fn score_entry(entry: &MemoryEntry, tokens: &[String]) -> f64 {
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
fn ranking_score(entry: &MemoryEntry, similarity: f64, now: i64) -> f64 {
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
fn now_ms() -> i64 {
    i64::try_from(super::time::now_ms()).unwrap_or(i64::MAX)
}

/// 按字符数截断，避免多字节字符被切坏。
fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

/// 列表条数收敛到 [1, 200]，防止接口一次拉爆内存。
fn clamp_list_limit(limit: usize) -> usize {
    limit.clamp(1, MAX_MEMORY_LIST_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;

    async fn store() -> MemoryStore {
        let database = Database::connect_in_memory().await.expect("内存数据库应可用");
        MemoryStore::new(database.pool().clone())
    }

    fn entry(title: &str, content: &str) -> NewMemory {
        NewMemory { title: title.to_owned(), content: content.to_owned(), ..Default::default() }
    }

    /// 直接批量造活条目，绕开写入校验，用来构造容量归档场景。
    ///
    /// 调用方只控制标题、置信度、最近命中时间三列，其余列取固定值，
    /// 保证测试观察到的差异只来自归档排序本身。
    async fn seed_rows(store: &MemoryStore, rows: &[(String, f64, i64)]) {
        // 单批插入行数：15 列 × 500 行远低于 SQLite 的绑定参数上限。
        const CHUNK_ROWS: usize = 500;
        for chunk in rows.chunks(CHUNK_ROWS) {
            let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
                "INSERT INTO ts_ai_memory \
                 (scope, scope_key, agent_id, title, content, source, trust, kind, \
                  confidence, provenance, source_run_id, created_at, updated_at, \
                  expires_at, last_hit_at) ",
            );
            builder.push_values(chunk, |mut row, (title, confidence, last_hit_at)| {
                row.push_bind("engagement")
                    .push_bind("default")
                    .push_bind("")
                    .push_bind(title.as_str())
                    .push_bind("容量归档测试正文")
                    .push_bind("tool")
                    .push_bind("untrusted")
                    .push_bind("fact")
                    .push_bind(*confidence)
                    .push_bind("")
                    .push_bind("")
                    // 造数时间固定，排序只受命中时间与置信度影响。
                    .push_bind(1_i64)
                    .push_bind(2_i64)
                    .push_bind(0_i64)
                    .push_bind(*last_hit_at);
            });
            builder.build().execute(&store.pool).await.expect("批量造数应成功");
        }
    }

    #[tokio::test]
    async fn scopes_are_isolated() {
        let store = store().await;
        store
            .write(
                MemoryScope::Run,
                "run-1",
                "agent-a",
                &entry("临时端口", "目标主机开放 8080 端口"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("run 作用域写入应成功");
        store
            .write(
                MemoryScope::Agent,
                "agent-a",
                "agent-a",
                &entry("主机版本", "目标主机是 Ubuntu 24.04"),
                MemorySource::Tool,
                MemoryTrust::Trusted,
            )
            .await
            .expect("agent 作用域写入应成功");
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("项目范围", "本次交战只测试 10.0.0.0/24"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .expect("engagement 作用域写入应成功");

        let run_hits =
            store.search(MemoryScope::Run, "run-1", "端口", 10).await.expect("run 检索应成功");
        assert_eq!(run_hits.len(), 1, "run 作用域只能看到自己的记忆");
        assert!(run_hits[0].content.contains("8080"));

        let agent_hits = store
            .search(MemoryScope::Agent, "agent-a", "端口", 10)
            .await
            .expect("agent 检索应成功");
        assert!(agent_hits.is_empty(), "agent 作用域不应看到 run 记忆");

        let engagement_hits = store
            .search(MemoryScope::Engagement, "default", "交战", 10)
            .await
            .expect("engagement 检索应成功");
        assert_eq!(engagement_hits.len(), 1);
    }

    /// 旧知识表迁移必须幂等：同样两条数据跑两次，第二次不能再写。
    #[tokio::test]
    async fn import_legacy_knowledge_is_idempotent() {
        let store = store().await;
        // 旧表有 title 唯一索引，两条的标题必须不同，否则造数就撞约束。
        for (kind, title, content) in [
            ("procedure", "重启服务", "systemctl restart nginx 后监听恢复"),
            ("environment", "目标主机", "10.10.10.7 运行 Ubuntu 22.04"),
        ] {
            sqlx::query(
                "INSERT INTO ts_ai_knowledge \
                 (session_id, kind, title, content, created_at, updated_at) \
                 VALUES ('legacy', ?, ?, ?, 1, 2)",
            )
            .bind(kind)
            .bind(title)
            .bind(content)
            .execute(&store.pool)
            .await
            .expect("旧知识表造数应成功");
        }

        assert_eq!(store.import_legacy_knowledge().await.expect("首次迁移"), 2);
        assert_eq!(store.import_legacy_knowledge().await.expect("重复迁移"), 0);

        let rows = sqlx::query(
            "SELECT title, kind, source, trust FROM ts_ai_memory \
             WHERE scope = 'global' AND scope_key = 'default' AND deleted_at = 0",
        )
        .fetch_all(&store.pool)
        .await
        .expect("回查迁移结果应成功");
        assert_eq!(rows.len(), 2, "重复迁移不能产生重复行");
        for row in rows {
            let title: String = row.try_get("title").expect("标题列");
            let kind: String = row.try_get("kind").expect("类型列");
            let source: String = row.try_get("source").expect("来源列");
            let trust: String = row.try_get("trust").expect("信任列");
            assert_eq!(source, "distill", "迁移来源必须标成蒸馏");
            assert_eq!(trust, "untrusted", "历史内容一律按不可信落库");
            // procedure 语义一一对应照搬，其余类型（这里是 environment）统一归 fact。
            let expected_kind = if title == "重启服务" { "procedure" } else { "fact" };
            assert_eq!(kind, expected_kind, "类型映射必须符合约定");
        }
    }

    /// 按标题遗忘要真的把条目从检索结果里拿掉，重复遗忘返回「没有」。
    #[tokio::test]
    async fn forget_by_title_soft_deletes() {
        let store = store().await;
        store
            .write(
                MemoryScope::Agent,
                "agent-f",
                "agent-f",
                &entry("旧标题", "旧标题下的正文结论"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("写入应成功");

        let forgotten = store
            .forget_by_title(MemoryScope::Agent, "agent-f", "旧标题")
            .await
            .expect("遗忘不应报错")
            .expect("应命中一条记忆");
        assert_eq!(forgotten.title, "旧标题");
        assert!(
            store.search(MemoryScope::Agent, "agent-f", "旧标题", 10).await.unwrap().is_empty(),
            "软删后检索必须看不到"
        );
        assert!(
            store
                .forget_by_title(MemoryScope::Agent, "agent-f", "旧标题")
                .await
                .expect("重复遗忘不应报错")
                .is_none(),
            "已删除的标题再忘一次应返回 None"
        );
    }
    #[tokio::test]
    async fn delete_removes_from_search() {
        let store = store().await;
        let written = store
            .write(
                MemoryScope::Agent,
                "agent-b",
                "agent-b",
                &entry("服务账号", "发现一个普通服务账号 svc_web"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("写入应成功");

        assert_eq!(
            store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().len(),
            1
        );
        assert!(store.delete(MemoryScope::Agent, "agent-b", written.id).await.unwrap());
        assert!(
            store.search(MemoryScope::Agent, "agent-b", "服务账号", 10).await.unwrap().is_empty(),
            "删除后检索必须为空"
        );
        // 跨作用域删除必须无效。
        let other = store
            .write(
                MemoryScope::Agent,
                "agent-b",
                "agent-b",
                &entry("端口备注", "22 端口只允许跳板访问"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert!(!store.delete(MemoryScope::Run, "run-x", other.id).await.unwrap());
    }

    #[tokio::test]
    async fn sensitive_content_is_rejected() {
        let store = store().await;
        let samples = [
            "登录口令 password=Hunter2",
            "Authorization: Bearer abcdef123456",
            "-----BEGIN RSA PRIVATE KEY-----",
            "云厂商密钥 AKIAIOSFODNN7EXAMPLE",
            "平台令牌 sk-live-1234567890",
        ];
        for sample in samples {
            let result = store
                .write(
                    MemoryScope::Run,
                    "run-sensitive",
                    "agent-a",
                    &entry("敏感样例", sample),
                    MemorySource::Tool,
                    MemoryTrust::Untrusted,
                )
                .await;
            assert!(result.is_err(), "敏感内容必须被拒绝：{sample}");
        }
    }

    /// 同标题同值重写：不产生新版本，只刷新元数据。
    #[tokio::test]
    async fn same_title_same_value_rewrites_in_place() {
        let store = store().await;
        let first = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "初始在 /home/user"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let second = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "初始在 /home/user"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_eq!(first.id, second.id, "同值重写必须落在同一条记忆上");
        let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
        assert_eq!(history.len(), 1, "同值重写不应制造空版本");
    }

    /// 同标题新值：旧版本标 `superseded_by`，列表只看到新值，历史链完整。
    #[tokio::test]
    async fn same_title_new_value_supersedes_old_version() {
        let store = store().await;
        let first = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "初始在 /home/user"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let second = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "切换后位于 /opt/app"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_ne!(first.id, second.id, "新值必须另起一行，不能覆盖旧版本");
        assert_eq!(second.superseded_by, None, "新版本自己必须是当前有效值");

        let listed = store.list(MemoryScope::Run, "run-2", 10).await.unwrap();
        assert_eq!(listed.len(), 1, "列表默认只返回当前有效版本");
        assert!(listed[0].content.contains("/opt/app"));

        let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
        assert_eq!(history.len(), 2, "历史链应保留旧版本");
        assert_eq!(history[0].id, second.id, "最新版本排在最前");
        assert_eq!(history[1].id, first.id);
        assert_eq!(history[1].superseded_by, Some(second.id), "旧版本必须指向新版本");
        assert!(history[1].content.contains("/home/user"));

        // 被取代的版本不参与后续覆盖判定：再写一次应接在当前有效值后面。
        let third = store
            .write(
                MemoryScope::Run,
                "run-2",
                "agent-a",
                &entry("当前目录", "最终位于 /srv"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let reloaded = store.list(MemoryScope::Run, "run-2", 10).await.unwrap();
        assert_eq!(reloaded[0].id, third.id);
        let history = store.history(MemoryScope::Run, "run-2", "当前目录", 10).await.unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[1].id, second.id);
        assert_eq!(history[1].superseded_by, Some(third.id));
    }

    /// 时间衰减：陈旧但标题完全命中的条目，应当排在近期但只命中正文的条目之后。
    #[tokio::test]
    async fn recency_decay_prefers_recent_entry() {
        let store = store().await;
        let stale = store
            .write(
                MemoryScope::Run,
                "run-decay",
                "agent-a",
                &NewMemory {
                    title: "alpha 陈旧结论".to_owned(),
                    content: "旧版本".to_owned(),
                    confidence: Some(1.0),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let fresh = store
            .write(
                MemoryScope::Run,
                "run-decay",
                "agent-a",
                &NewMemory {
                    title: "近期观察".to_owned(),
                    content: "alpha 新版本".to_owned(),
                    confidence: Some(1.0),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();

        // 把陈旧条目的更新时间推到 4 个半衰期之前：时间权重只剩 1/16。
        let stale_time = now_ms() - RECENCY_HALF_LIFE_MS * 4;
        sqlx::query("UPDATE ts_ai_memory SET updated_at = ? WHERE id = ?")
            .bind(stale_time)
            .bind(stale.id)
            .execute(&store.pool)
            .await
            .unwrap();

        let hits = store.search(MemoryScope::Run, "run-decay", "alpha", 10).await.unwrap();
        assert_eq!(hits.len(), 2, "衰减只改变排序，不能改变返回集合");
        assert_eq!(hits[0].id, fresh.id, "近期低相似条目应超过陈旧高相似条目");
        assert_eq!(hits[1].id, stale.id);
    }

    /// 置信度：时间与相似度相同时，高置信度条目排在前面。
    #[tokio::test]
    async fn confidence_breaks_similarity_ties() {
        let store = store().await;
        let low = store
            .write(
                MemoryScope::Run,
                "run-confidence",
                "agent-a",
                &NewMemory {
                    title: "端口 低置信".to_owned(),
                    content: "待复核".to_owned(),
                    confidence: Some(0.2),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        let high = store
            .write(
                MemoryScope::Run,
                "run-confidence",
                "agent-a",
                &NewMemory {
                    title: "端口 高置信".to_owned(),
                    content: "已确认".to_owned(),
                    confidence: Some(0.9),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();

        // 两个条目的相似度都是标题全命中 1.0；把更新时间对齐后只比置信度。
        let same_time = now_ms();
        for id in [low.id, high.id] {
            sqlx::query("UPDATE ts_ai_memory SET updated_at = ? WHERE id = ?")
                .bind(same_time)
                .bind(id)
                .execute(&store.pool)
                .await
                .unwrap();
        }

        let hits = store.search(MemoryScope::Run, "run-confidence", "端口", 10).await.unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, high.id, "高置信度条目应排在前");
    }

    /// 检索命中后刷新 `last_hit_at`，返回值与落库值保持一致。
    #[tokio::test]
    async fn search_updates_last_hit_at() {
        let store = store().await;
        let written = store
            .write(
                MemoryScope::Run,
                "run-hit",
                "agent-a",
                &entry("命中时间", "记录一次检索命中"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_eq!(written.last_hit_at, 0, "新写入的条目从未命中");

        let hits = store.search(MemoryScope::Run, "run-hit", "命中时间", 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].last_hit_at > 0, "返回条目应带上本次命中时间");

        let reloaded = store.load_by_id(written.id).await.unwrap().unwrap();
        assert_eq!(reloaded.last_hit_at, hits[0].last_hit_at, "落库值应与返回值一致");
    }

    #[tokio::test]
    async fn export_passes_schema_and_rejects_bad_payload() {
        let store = store().await;
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("范围限制", "禁止测试生产数据库"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();
        let exported = store.export(MemoryScope::Engagement, "default").await.unwrap();
        validate_export(&exported).expect("正常导出应通过 schema 校验");

        let mut broken = exported.clone();
        broken["entries"][0]["scope"] = json!("galaxy");
        assert!(validate_export(&broken).is_err(), "非法 scope 必须被拒绝");
        let mut missing = exported;
        missing["entries"][0].as_object_mut().unwrap().remove("content");
        assert!(validate_export(&missing).is_err(), "缺字段必须被拒绝");
    }

    /// 软删除只打墓碑：检索与列表都看不到，restore 之后原条目回来。
    #[tokio::test]
    async fn soft_delete_hides_entry_and_restore_brings_it_back() {
        let store = store().await;
        let written = store
            .write(
                MemoryScope::Agent,
                "agent-c",
                "agent-c",
                &entry("代理配置", "目标走 10.9.0.1:3128 代理"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("写入应成功");

        assert!(store.delete(MemoryScope::Agent, "agent-c", written.id).await.unwrap());
        assert!(
            store.search(MemoryScope::Agent, "agent-c", "代理", 10).await.unwrap().is_empty(),
            "软删除后检索必须为空"
        );
        assert!(
            store.list(MemoryScope::Agent, "agent-c", 10).await.unwrap().is_empty(),
            "软删除后列表也必须为空"
        );

        assert!(
            store.restore(MemoryScope::Agent, "agent-c", written.id).await.unwrap(),
            "30 天保留窗口内应可以恢复"
        );
        let restored = store.search(MemoryScope::Agent, "agent-c", "代理", 10).await.unwrap();
        assert_eq!(restored.len(), 1, "恢复后应重新可检索");
        assert_eq!(restored[0].id, written.id, "恢复的必须是原条目而不是新副本");
    }

    /// global 作用域独立于交战：同标题在两边各存一份，互不覆盖。
    #[tokio::test]
    async fn global_scope_is_isolated_from_engagement() {
        let store = store().await;
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("排查顺序", "先看进程再看网络连接"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();
        store
            .write(
                MemoryScope::Global,
                "default",
                "",
                &entry("排查顺序", "先看登录日志再看进程"),
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();

        let global = store.list(MemoryScope::Global, "default", 10).await.unwrap();
        let engagement = store.list(MemoryScope::Engagement, "default", 10).await.unwrap();
        assert_eq!(global.len(), 1);
        assert_eq!(engagement.len(), 1);
        assert!(global[0].content.contains("登录日志"), "global 不得被 engagement 覆盖");
        assert!(engagement[0].content.contains("网络连接"));
    }

    /// 类型、置信度、证据来源写入后按原值回读；越界与未知值按规约归一化。
    #[tokio::test]
    async fn kind_confidence_and_provenance_round_trip() {
        let store = store().await;
        let written = store
            .write(
                MemoryScope::Run,
                "run-meta",
                "agent-a",
                &NewMemory {
                    title: "提权路径".to_owned(),
                    content: "目标存在可写服务目录".to_owned(),
                    kind: "procedure".to_owned(),
                    confidence: Some(0.8),
                    provenance: "evidence-42".to_owned(),
                    source_run_id: "run-meta".to_owned(),
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_eq!(written.kind, "procedure");
        assert!((written.confidence - 0.8).abs() < f64::EPSILON);
        assert_eq!(written.provenance, "evidence-42");
        assert_eq!(written.source_run_id, "run-meta");
        assert!(written.superseded_by.is_none(), "新写入的条目不应带取代者");
        assert_eq!(written.deleted_at, 0);

        // 越界置信度夹到上界，而不是把非法数值落库。
        let clamped = store
            .write(
                MemoryScope::Run,
                "run-meta",
                "agent-a",
                &NewMemory {
                    title: "越界置信度".to_owned(),
                    content: "测试夹紧".to_owned(),
                    confidence: Some(7.5),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert!((clamped.confidence - MAX_MEMORY_CONFIDENCE).abs() < f64::EPSILON);

        // 未知类型落到 fact，空串同样按事实处理。
        let fallback = store
            .write(
                MemoryScope::Run,
                "run-meta",
                "agent-a",
                &NewMemory {
                    title: "未知类型".to_owned(),
                    content: "测试归一化".to_owned(),
                    kind: "rumour".to_owned(),
                    ..Default::default()
                },
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .unwrap();
        assert_eq!(fallback.kind, DEFAULT_MEMORY_KIND);
    }

    /// 导出校验覆盖 global 与 v2 新字段：合法通过，非法 kind / 缺 confidence 拒绝。
    #[tokio::test]
    async fn export_validation_covers_v2_fields() {
        let store = store().await;
        store
            .write(
                MemoryScope::Global,
                "default",
                "",
                &NewMemory {
                    title: "通用流程".to_owned(),
                    content: "先收集再验证".to_owned(),
                    kind: "preference".to_owned(),
                    confidence: Some(0.9),
                    ..Default::default()
                },
                MemorySource::User,
                MemoryTrust::Trusted,
            )
            .await
            .unwrap();
        let exported = store.export(MemoryScope::Global, "default").await.unwrap();
        assert_eq!(exported["version"], json!(MEMORY_EXPORT_VERSION));
        validate_export(&exported).expect("global 导出应通过校验");

        let mut bad_kind = exported.clone();
        bad_kind["entries"][0]["kind"] = json!("rumour");
        assert!(validate_export(&bad_kind).is_err(), "非法 kind 必须被拒绝");

        let mut missing_confidence = exported;
        missing_confidence["entries"][0].as_object_mut().unwrap().remove("confidence");
        assert!(validate_export(&missing_confidence).is_err(), "缺 confidence 必须被拒绝");
    }

    #[test]
    fn sensitive_detector_covers_common_shapes() {
        assert!(find_sensitive("password: 123456").is_some());
        assert!(find_sensitive("Bearer token abc").is_some());
        assert!(find_sensitive("-----BEGIN OPENSSH PRIVATE KEY-----").is_some());
        assert!(find_sensitive("ghp_abcdefghijklmnop").is_some());
        assert!(find_sensitive("目标主机开放 8080 端口").is_none());
    }
    #[tokio::test]
    async fn normalized_title_merges_variant_spelling() {
        let store = store().await;
        let first = store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("目标主机端口", "10.0.1.5 开放 445"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("首次写入应成功");
        // 只差内部空格与句尾标点：归一化键相同，必须落到同一行。
        let second = store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry(" 目标 主机端口。", "10.0.1.5 开放 445 与 3389"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("变体写法应合并");
        assert_eq!(second.id, first.id, "归一化标题相同应复用旧行");
        assert_eq!(second.title, "目标 主机端口。", "标题应被新写法覆盖");
        let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
        assert_eq!(listed.len(), 1, "合并后库里只应剩一条");
        assert!(listed[0].content.contains("3389"), "正文应更新为新内容");
    }

    #[tokio::test]
    async fn similar_content_returns_hint_without_merging() {
        let store = store().await;
        // 正文刻意写长：相似度按整段文本计算，长正文能让标题差异的影响变小。
        let body = "10.0.1.5 的 445 端口开放，SMB 版本 3.1.1，匿名登录被拒绝，签名要求开启，\
SMB1 已禁用；后续可尝试用已获取的普通域账号做只读枚举，核对共享列表与 ACL 配置，\
并记录每一步的原始回显，便于后续复盘与取证留存；如果只读枚举同样被拒绝，\
改走凭据喷洒之前必须先确认账号锁定策略，避免把账号锁死影响后续行动";
        let first = store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("SMB 探测结论", body),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("首次写入应成功");
        let outcome = store
            .write_with_hint(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("SMB 复测结论", body),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("第二次写入应成功");
        // 标题不同、正文逐字相同：只提示不合并，否则两条不同结论会被静默吞掉。
        let hint = outcome.merge_hint.expect("应该给出疑似重复提示");
        assert_eq!(hint.id, first.id, "提示应指向已有条目");
        assert!(hint.similarity > MERGE_HINT_THRESHOLD, "相似度应超过阈值");
        let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
        assert_eq!(listed.len(), 2, "提示不等于合并，两条都应保留");
    }

    #[tokio::test]
    async fn different_kind_never_hints() {
        let store = store().await;
        let body = "10.0.1.5 的 445 端口开放，SMB 版本 3.1.1，匿名登录被拒绝，签名要求开启";
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("SMB 事实", body),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("事实写入应成功");
        let mut procedure = entry("SMB 流程", body);
        procedure.kind = "procedure".to_owned();
        let outcome = store
            .write_with_hint(
                MemoryScope::Engagement,
                "default",
                "",
                &procedure,
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("流程写入应成功");
        assert!(outcome.merge_hint.is_none(), "类型不同不应提示重复");
    }

    #[tokio::test]
    async fn unchanged_rewrite_has_no_hint() {
        let store = store().await;
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("重复结论", "同一份正文"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("首次写入应成功");
        let outcome = store
            .write_with_hint(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("重复结论", "同一份正文"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("重写应成功");
        assert!(outcome.merge_hint.is_none(), "同值重写不新建行，不应提示重复");
        let listed = store.list(MemoryScope::Engagement, "default", 10).await.expect("列表应成功");
        assert_eq!(listed.len(), 1, "同值重写不应产生第二条");
    }

    /// 容量归档：第 5001 条写入后归档「最久未命中」的那条，并从活视图消失。
    #[tokio::test]
    async fn cap_archives_oldest_unhit_and_hides_from_views() {
        let store = store().await;
        // index 0 命中时间最旧，其余依次更近；置信度一致，排序变量只剩命中时间。
        let rows: Vec<(String, f64, i64)> = (0..5000)
            .map(|index| {
                let title = if index == 0 {
                    "唯一归档目标".to_owned()
                } else {
                    format!("容量测试条目 {index}")
                };
                (title, 0.9, index as i64 + 1)
            })
            .collect();
        seed_rows(&store, &rows).await;

        let archived_id: i64 = sqlx::query_scalar(
            "SELECT id FROM ts_ai_memory WHERE title = ? ORDER BY id ASC LIMIT 1",
        )
        .bind("唯一归档目标")
        .fetch_one(&store.pool)
        .await
        .expect("应能查到目标行");

        // 触发一次真实写入，让容量检查跑起来。
        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("触发归档的新条目", "容量压满后的第 5001 条"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("压满容量后写入仍应成功");

        let archived_at: i64 =
            sqlx::query_scalar("SELECT archived_at FROM ts_ai_memory WHERE id = ?")
                .bind(archived_id)
                .fetch_one(&store.pool)
                .await
                .expect("应能回查归档时间");
        assert!(archived_at > 0, "最久未命中的条目应被归档");
        let archived_total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ts_ai_memory WHERE archived_at <> 0")
                .fetch_one(&store.pool)
                .await
                .expect("应能统计归档条目");
        assert_eq!(archived_total, 1, "只超出 1 条，应只归档 1 条");

        let listed = store
            .list(MemoryScope::Engagement, "default", MAX_MEMORY_LIST_LIMIT)
            .await
            .expect("列表应成功");
        assert!(listed.iter().all(|item| item.id != archived_id), "列表不应返回已归档条目");

        let hits = store
            .search(MemoryScope::Engagement, "default", "唯一归档目标", 10)
            .await
            .expect("检索应成功");
        // 新写入的条目标题里也带“归档”，检索会命中它；这里只关心被归档的那条。
        assert!(hits.iter().all(|item| item.id != archived_id), "检索不应返回已归档条目");

        let exported = store.export(MemoryScope::Engagement, "default").await.expect("导出应成功");
        let entries = exported["entries"].as_array().expect("导出应含 entries 数组");
        assert_eq!(
            entries.len(),
            MAX_MEMORY_ENTRIES_PER_PROJECT as usize,
            "导出应覆盖整个作用域，不被列表条数上限截断"
        );
        assert!(
            entries.iter().all(|item| item["id"].as_i64() != Some(archived_id)),
            "导出不应包含已归档条目"
        );

        let history = store
            .history(MemoryScope::Engagement, "default", "唯一归档目标", 10)
            .await
            .expect("历史查询应成功");
        assert_eq!(history.len(), 1, "历史链应保留归档条目");
        assert!(history[0].archived_at > 0, "历史链里的归档时间应与落库一致");
    }

    /// 命中时间相同时，低置信度条目先被归档，而不是按写入顺序淘汰。
    #[tokio::test]
    async fn cap_archives_low_confidence_before_same_hit_rows() {
        let store = store().await;
        let rows: Vec<(String, f64, i64)> = (0..5000)
            .map(|index| {
                if index == 0 {
                    ("低置信度目标".to_owned(), 0.05, 777_i64)
                } else {
                    (format!("置信度测试条目 {index}"), 0.95, 777_i64)
                }
            })
            .collect();
        seed_rows(&store, &rows).await;

        store
            .write(
                MemoryScope::Engagement,
                "default",
                "",
                &entry("触发置信度归档", "命中时间全部相同，只比置信度"),
                MemorySource::Tool,
                MemoryTrust::Untrusted,
            )
            .await
            .expect("压满容量后写入仍应成功");

        let archived_at: i64 =
            sqlx::query_scalar("SELECT archived_at FROM ts_ai_memory WHERE title = ?")
                .bind("低置信度目标")
                .fetch_one(&store.pool)
                .await
                .expect("应能回查目标行");
        assert!(archived_at > 0, "低置信度条目应先被归档");
        let archived_total: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ts_ai_memory WHERE archived_at <> 0")
                .fetch_one(&store.pool)
                .await
                .expect("应能统计归档条目");
        assert_eq!(archived_total, 1, "其余条目置信度更高，不应被归档");
    }
}
