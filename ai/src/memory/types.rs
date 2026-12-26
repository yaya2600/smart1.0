//! 长期记忆领域类型与常量定义。
//!
//! 从 memory.rs 拆出，使存储实现与数据结构解耦。

use serde::{Deserialize, Serialize};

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
pub(super) const MAX_MEMORY_ENTRIES_PER_PROJECT: i64 = 5000;
/// agent 作用域记忆的默认存活时间：30 天（毫秒）。
pub(super) const AGENT_MEMORY_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 记忆导出格式版本；结构变更时递增，导入方据此拒绝旧格式。
/// M5 增加 kind/confidence/provenance/软删除字段，版本从 1 升到 2。
pub const MEMORY_EXPORT_VERSION: i64 = 2;
/// 记忆类型的缺省值：没有明确类型时按事实记录。
pub(super) const DEFAULT_MEMORY_KIND: &str = "fact";
/// 记忆置信度的缺省值：未标置信度时按中等可信处理，避免新条目压过人工确认的旧条目。
pub const DEFAULT_MEMORY_CONFIDENCE: f64 = 0.5;
/// 置信度下界：0 表示完全不可信但保留记录，用于审计与后续复核。
pub(super) const MIN_MEMORY_CONFIDENCE: f64 = 0.0;
/// 置信度上界：1 表示操作员已确认的事实。
pub(super) const MAX_MEMORY_CONFIDENCE: f64 = 1.0;
/// 置信度参与排序时的下界：0 置信度仍保留记录，但排序时按 0.1 计权，
/// 避免它被永久压到所有条目之后而完全失去被复核的机会。
pub(super) const MIN_CONFIDENCE_WEIGHT: f64 = 0.1;
/// 标题命中的权重：标题是人工提炼的结论，命中标题通常比命中正文更相关。
pub(super) const TITLE_MATCH_WEIGHT: f64 = 6.0;
/// agent_id 命中的权重：用于同一主机上的定向检索，低于标题、高于正文。
pub(super) const AGENT_MATCH_WEIGHT: f64 = 2.0;
/// 正文命中的权重：正文信息量大但噪声也大，作为最弱的相关性证据。
pub(super) const CONTENT_MATCH_WEIGHT: f64 = 1.0;
/// 记忆时间衰减的半衰期：90 天（毫秒）。90 天后旧条目的时间权重减半。
pub(super) const RECENCY_HALF_LIFE_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// 指数衰减的底数；半衰期定义决定此处固定为 0.5。
pub(super) const RECENCY_DECAY_BASE: f64 = 0.5;
/// 疑似重复提示阈值：同类型且文本相似度高于该值时只提示、不自动合并。
///
/// 阈值刻意定得很高：0.92 只覆盖「几乎逐字相同」的情况，措辞接近但结论
/// 不同的记录不会被误判，真正需要合并的语义重复交给操作员决定。
pub(super) const MERGE_HINT_THRESHOLD: f64 = 0.92;
/// 相似度按字符二元组（shingle）切分；高阈值下对近重复文本最稳定。
pub(super) const SIMILARITY_SHINGLE_CHARS: usize = 2;
/// 软删除墓碑的保留时长：30 天（毫秒），与取证留存的常用窗口一致。
pub(super) const SOFT_DELETE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// 证据来源字段最大字符数；通常是 evidence id 或一句人工说明。
pub const MAX_MEMORY_PROVENANCE_CHARS: usize = 512;
/// 作用域键 / 来源 run id 的最大字符数；超长输入截断，避免脏键撑爆索引。
pub(super) const MAX_MEMORY_SCOPE_KEY_CHARS: usize = 128;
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
