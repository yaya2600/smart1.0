//! 目标主机文件索引的元数据层（`docs/AI-KNOWLEDGE-PLAN.md` §6，默认关闭）。
//!
//! 这一层只处理 **元数据**：路径、是否目录、大小、修改时间。它不读取、不下载、
//! 不缓存任何文件内容——「内容按需抓取」只能由操作员对命中候选显式发起
//! `file_transfer`（下载）并沿用既有审批，本模块没有任何网络或磁盘 I/O。
//!
//! 三件事：
//! - [`remote_namespace`]：把 agent id 映射到与本地仓库物理隔离的命名空间；
//! - [`parse_listing`]：解析 agent `dir` 命令的文本回包（两种现有格式）；
//! - [`plan_remote_changes`]：按目录深度做容量截断，产出增量计划（added /
//!   updated / unchanged / deleted），并标注是否不完整。
//!
//! 已知精度限制：`dir` 文本回包的大小列是 1000 进制两位小数（如 `2.05 kB`），
//! 修改时间是分钟粒度。因此「同分钟内、同显示精度」的改动可能漏检；发现候选
//! 后下载实际内容并比对内容哈希才能最终确认（下载不在本模块职责内）。

use std::collections::BTreeMap;

use serde_json::json;

use crate::Database;
use crate::TeamserverError;
use crate::audit::{AuditDetails, AuditResultStatus, record_operator_action};

/// 命名空间前缀：`remote-fs:<agent_id>`。
///
/// 方案文档写作 `remote:<agent_id>`；库内 `source_kind()` 用 `remote-fs` 前缀
/// 识别 `remote-fs` 来源类型，这里取 `remote-fs:` 与库内类型保持一致，展示层
/// 可缩写为 `remote:`。两种前缀都接受见 [`remote_agent_id`]。
pub const REMOTE_NAMESPACE_PREFIX: &str = "remote-fs:";
/// 别名前缀，仅用于读取历史/展示层的 `remote:<agent_id>` 写法。
pub const REMOTE_NAMESPACE_ALIAS_PREFIX: &str = "remote:";
/// 知识库来源类型；与 `kb/schema.rs` 的 `kind` 取值一致。
pub const REMOTE_SOURCE_KIND: &str = "remote-fs";
/// 目标主机文件索引默认是否开启；§6 要求默认关闭（文件列表本身是敏感信息）。
pub const REMOTE_INDEX_DEFAULT_ENABLED: bool = false;
/// 单个 agent 的默认条目上限：20 万条（§6 容量）。
pub const REMOTE_MAX_ENTRIES: usize = 200_000;
/// 审计动作名：开启目标主机文件索引。
pub const REMOTE_AUDIT_ACTION_ENABLED: &str = "ai.remote_index.enabled";
/// 审计目标类型：目标主机文件索引。
pub const REMOTE_AUDIT_TARGET_KIND: &str = "ai_remote_index";

/// `dir` 文本回包中修改时间列的固定宽度：`DD/MM/YYYY  HH:MM` 共 17 字节。
const LISTING_MODIFIED_LEN: usize = 17;
/// `<DIR>` 标记列起始偏移（修改时间列 17 + 4 个空格）。
const LISTING_DIR_FLAG_OFFSET: usize = 21;
/// `<DIR>` 标记列宽度（固定 5 字节，非目录时全是空格）。
const LISTING_DIR_FLAG_LEN: usize = 5;
/// 大小列起始偏移（标记列结束 26 + 2 个空格）。
const LISTING_SIZE_OFFSET: usize = 28;
/// 大小列宽度（固定 12 字节）。
const LISTING_SIZE_LEN: usize = 12;
/// 名称列起始偏移（大小列结束 40 + 3 个空格）。
const LISTING_NAME_OFFSET: usize = 43;
/// 行最小长度：至少要有完整的名称列起点。
const LISTING_MIN_LINE_LEN: usize = LISTING_NAME_OFFSET;
/// 目录标记文本；`dir` 回包用它区分目录与文件。
const LISTING_DIR_TEXT: &str = "<DIR>";
/// 大小单位到字节的换算表；与 `dispatch::transfer::byte_count` 的 1000 进制一致。
const SIZE_UNITS: [(&str, u64); 5] =
    [("B", 1), ("kB", 1_000), ("MB", 1_000_000), ("GB", 1_000_000_000), ("TB", 1_000_000_000_000)];
/// `dir` 在无命中时的固定回包，解析时应被忽略。
const LISTING_EMPTY_TEXT: &str = "No file or folder was found";
/// `dir` 目录头的前缀；解析时应被忽略。
const LISTING_HEADER_PREFIX: &str = "Directory of";

/// 目标主机上的一个条目（只含元数据，不含内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// 代理上报的原始路径；Windows 用反斜杠，Linux 用斜杠，不在这里改写。
    pub path: String,
    /// 是否为目录；目录不参与内容下载候选。
    pub is_dir: bool,
    /// 字节数；目录固定 0，`dir --list-only` 无法给出大小也记 0。
    pub bytes: u64,
    /// 规范化的修改时间 `YYYY-MM-DDTHH:MM`（本地时区，分钟粒度）；
    /// `dir --list-only` 等无法给出时间的来源为 `None`。
    pub modified: Option<String>,
}

/// 目标主机文件索引的开关与容量配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteIndexConfig {
    /// 是否开启；默认 [`REMOTE_INDEX_DEFAULT_ENABLED`]（关闭）。
    pub enabled: bool,
    /// 单 agent 条目上限；超出按目录深度截断并标注不完整。
    pub max_entries: usize,
}

impl Default for RemoteIndexConfig {
    fn default() -> Self {
        Self { enabled: REMOTE_INDEX_DEFAULT_ENABLED, max_entries: REMOTE_MAX_ENTRIES }
    }
}

impl RemoteIndexConfig {
    /// 显式开启并指定条目上限（测试与运维用；生产开启必须经审计函数记录）。
    pub fn enabled_with_limit(max_entries: usize) -> Self {
        Self { enabled: true, max_entries }
    }
}

/// 一次元数据比对的结果；只描述「要写哪些行」，不含任何文件内容。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RemoteScanPlan {
    /// 本次索引是否真的开启；关闭时所有列表为空，调用方不得隐式索引。
    pub enabled: bool,
    /// 截断前实际收到的条目数（关闭时为 0）。
    pub observed_entries: usize,
    /// 新增条目，按路径升序。
    pub added: Vec<RemoteEntry>,
    /// 大小或修改时间变化的条目，按路径升序。
    pub updated: Vec<RemoteEntry>,
    /// 元数据完全一致的条目数。
    pub unchanged: usize,
    /// 上轮存在、本轮已消失的路径，按路径升序。
    pub deleted: Vec<String>,
    /// 是否因条目上限丢掉了部分条目（工作副本必须标注「不完整」）。
    pub truncated: bool,
    /// 截断时保留的最大目录深度（根目录为 0）；未截断为 `None`。
    pub depth_cut_at: Option<usize>,
}

impl RemoteScanPlan {
    /// 需要写库的条目数（新增 + 更新）。
    pub fn changed_count(&self) -> usize {
        self.added.len() + self.updated.len()
    }

    /// 是否没有任何动作可做。
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.updated.is_empty()
            && self.deleted.is_empty()
            && self.unchanged == 0
    }
}

/// 把 agent id 映射为知识库命名空间：`remote-fs:<agent_id>`。
pub fn remote_namespace(agent_id: &str) -> String {
    format!("{REMOTE_NAMESPACE_PREFIX}{agent_id}")
}

/// 从命名空间反解 agent id；同时接受 `remote-fs:` 与 `remote:` 两种前缀。
pub fn remote_agent_id(namespace: &str) -> Option<&str> {
    namespace
        .strip_prefix(REMOTE_NAMESPACE_PREFIX)
        .or_else(|| namespace.strip_prefix(REMOTE_NAMESPACE_ALIAS_PREFIX))
        .filter(|rest| !rest.is_empty())
}

/// 计算路径的目录深度：根目录为 0，每多一层加一。
///
/// 只用于截断排序，不做路径合法性校验。Windows 盘符前缀（`C:`）不计层。
pub fn path_depth(path: &str) -> usize {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let mut components: Vec<&str> =
        trimmed.split(['/', '\\']).filter(|part| !part.is_empty()).collect();
    // 盘符（`C:`）是卷标识，不是目录层级。
    if components.first().is_some_and(|first| first.len() == 2 && first.ends_with(':')) {
        components.remove(0);
    }
    // 最后一个组件是文件或目录本身，其父目录层数 = 组件数 - 1。
    components.len().saturating_sub(1)
}

/// 解析 `dir` 文本回包，返回全部条目。
///
/// 支持两种现有格式（见 `dispatch::filesystem::directory`）：
/// 1. 明细格式：`DD/MM/YYYY  HH:MM    <DIR>    <size>   <name>`；
/// 2. `--list-only` 格式：每行一个绝对路径（无大小、无时间，无法区分目录）。
///
/// `base_dir` 是被列举的目录。明细格式的名称列只有条目名，必须拼到它后面，
/// 否则不同目录下的同名文件会在增量比对里互相覆盖。
///
/// 空回合、目录头、`N File(s)` / `N Folder(s)` 汇总行会被忽略。
pub fn parse_listing(output: &str, base_dir: &str) -> Vec<RemoteEntry> {
    let mut rows = Vec::new();
    for line in output.lines() {
        if let Some(mut entry) = parse_listing_row(line) {
            entry.path = join_entry_path(base_dir, &entry.path);
            rows.push(entry);
        }
    }
    if !rows.is_empty() {
        return rows;
    }
    // 明细格式一条都没命中时，按 --list-only 的纯路径格式再试一次。
    output
        .lines()
        .filter_map(parse_listing_path_line)
        .map(|path| RemoteEntry { path, is_dir: false, bytes: 0, modified: None })
        .collect()
}

/// 解析明细格式的一行；不符合固定列宽布局时返回 `None`。
fn parse_listing_row(line: &str) -> Option<RemoteEntry> {
    let bytes = line.as_bytes();
    if bytes.len() < LISTING_MIN_LINE_LEN {
        return None;
    }
    // 修改时间列：DD/MM/YYYY  HH:MM
    if bytes.get(2) != Some(&b'/') || bytes.get(5) != Some(&b'/') {
        return None;
    }
    if bytes.get(10) != Some(&b' ') || bytes.get(11) != Some(&b' ') {
        return None;
    }
    if bytes.get(14) != Some(&b':') {
        return None;
    }
    // 三个分隔列必须全是空格，否则说明列宽漂移（agent 版本不一致）。
    if &bytes[LISTING_MODIFIED_LEN..LISTING_DIR_FLAG_OFFSET] != b"    " {
        return None;
    }
    let flag_start = LISTING_DIR_FLAG_OFFSET;
    let flag_end = flag_start + LISTING_DIR_FLAG_LEN;
    let size_start = LISTING_SIZE_OFFSET;
    let size_end = size_start + LISTING_SIZE_LEN;
    if &bytes[flag_end..size_start] != b"  " || &bytes[size_end..LISTING_NAME_OFFSET] != b"   " {
        return None;
    }

    let day = parse_two_digits(bytes, 0)?;
    let month = parse_two_digits(bytes, 3)?;
    let year = parse_four_digits(bytes, 6)?;
    let hour = parse_two_digits(bytes, 12)?;
    let minute = parse_two_digits(bytes, 15)?;
    let modified = canonical_modified(day, month, year, hour, minute)?;

    let flag_text = std::str::from_utf8(&bytes[flag_start..flag_end]).ok()?.trim();
    let is_dir = flag_text == LISTING_DIR_TEXT;

    let size_text = std::str::from_utf8(&bytes[size_start..size_end]).ok()?.trim();
    let bytes_len = if is_dir {
        // 目录行的大小列固定为空，出现数字说明解析错位。
        if !size_text.is_empty() {
            return None;
        }
        0
    } else {
        parse_byte_count(size_text)?
    };

    let name =
        String::from_utf8_lossy(&bytes[LISTING_NAME_OFFSET..]).trim_end().trim_start().to_owned();
    if name.is_empty() {
        return None;
    }
    Some(RemoteEntry { path: name, is_dir, bytes: bytes_len, modified: Some(modified) })
}

/// 解析 `--list-only` 的一行：只收绝对路径，其它文本一律丢弃。
fn parse_listing_path_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed == LISTING_EMPTY_TEXT
        || trimmed.starts_with(LISTING_HEADER_PREFIX)
    {
        return None;
    }
    // 绝对路径判定：`/...`、`\\server\...`，或 `X:\` / `X:/` 盘符开头。
    let absolute = trimmed.starts_with('/')
        || trimmed.starts_with("\\\\")
        || trimmed.as_bytes().get(1).is_some_and(|second| *second == b':' && trimmed.len() > 2);
    if !absolute {
        return None;
    }
    Some(trimmed.to_owned())
}

/// 把明细格式的条目名拼到被列举的目录后面，得到可跨目录去重的完整路径。
///
/// 分隔符跟随 `base_dir` 的写法：Windows 盘符或反斜杠路径用 `\\`，其余用 `/`。
fn join_entry_path(base_dir: &str, name: &str) -> String {
    if base_dir.is_empty() {
        return name.to_owned();
    }
    // 根目录已经以分隔符结尾（`C:\\` 或 `/`）时直接拼接，避免出现双分隔符。
    if base_dir.ends_with(['/', '\\']) {
        return format!("{base_dir}{name}");
    }
    let separator = if base_dir.contains('\\') || base_dir.as_bytes().get(1) == Some(&b':') {
        '\\'
    } else {
        '/'
    };
    format!("{base_dir}{separator}{name}")
}

/// 把 `byte_count` 的显示文本还原成近似字节数（1000 进制，两位小数）。
///
/// 精度损失是刻意的：回包本身只有两位小数，索引只用它做「变没变」的初判。
pub fn parse_byte_count(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (value_text, unit_text) = trimmed.rsplit_once(' ')?;
    let unit = SIZE_UNITS.iter().find(|(name, _)| *name == unit_text)?;
    if unit.0 == "B" {
        return value_text.parse::<u64>().ok();
    }
    let value = value_text.parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    // 四舍五入到整数字节；f64 → u64 的 as 转换在 Rust 中饱和，不会回绕。
    Some((value * unit.1 as f64).round() as u64)
}

/// 两位十进制数字。
fn parse_two_digits(bytes: &[u8], at: usize) -> Option<u32> {
    let high = *bytes.get(at)?;
    let low = *bytes.get(at + 1)?;
    if !high.is_ascii_digit() || !low.is_ascii_digit() {
        return None;
    }
    Some(u32::from(high - b'0') * 10 + u32::from(low - b'0'))
}

/// 四位十进制数字（年份）。
fn parse_four_digits(bytes: &[u8], at: usize) -> Option<u32> {
    let mut value = 0u32;
    for offset in 0..4 {
        let digit = *bytes.get(at + offset)?;
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(digit - b'0');
    }
    Some(value)
}

/// 校验日期时间范围并规范化为 `YYYY-MM-DDTHH:MM`；越界返回 `None`。
fn canonical_modified(day: u32, month: u32, year: u32, hour: u32, minute: u32) -> Option<String> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}"))
}

/// 比对上一轮与这一轮的元数据，产出增量计划。
///
/// - 关闭时直接返回空计划，不读取、不比较任何条目（AC1：默认关闭且无隐式索引）；
/// - 超过 `max_entries` 时按目录深度从浅到深保留，深度相同按路径升序，
///   并设置 `truncated` 与 `depth_cut_at`（AC4）；
/// - 删除判断基于完整条目集，避免把「被截断掉」的条目误判为删除；
/// - 本函数只产出元数据动作，不产生任何下载请求（AC3）。
pub fn plan_remote_changes(
    previous: &BTreeMap<String, RemoteEntry>,
    current: &[RemoteEntry],
    config: &RemoteIndexConfig,
) -> RemoteScanPlan {
    if !config.enabled {
        return RemoteScanPlan::default();
    }

    // 同一路径重复上报时保留第一次出现的条目（agent 不会重复，防御性处理）。
    let mut current_map: BTreeMap<String, RemoteEntry> = BTreeMap::new();
    for entry in current {
        current_map.entry(entry.path.clone()).or_insert_with(|| entry.clone());
    }

    let observed_entries = current_map.len();
    let mut ordered: Vec<RemoteEntry> = current_map.values().cloned().collect();
    // 浅层优先：先按目录深度升序，同深度再按路径升序，保证截断点可复现。
    ordered.sort_by(|left, right| {
        path_depth(&left.path)
            .cmp(&path_depth(&right.path))
            .then_with(|| left.path.cmp(&right.path))
    });
    let truncated = ordered.len() > config.max_entries;
    ordered.truncate(config.max_entries);
    let depth_cut_at =
        if truncated { ordered.last().map(|entry| path_depth(&entry.path)) } else { None };

    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut unchanged = 0usize;
    for entry in ordered {
        match previous.get(&entry.path) {
            None => added.push(entry),
            Some(old) if metadata_changed(old, &entry) => updated.push(entry),
            Some(_) => unchanged += 1,
        }
    }
    added.sort_by(|left, right| left.path.cmp(&right.path));
    updated.sort_by(|left, right| left.path.cmp(&right.path));

    // 删除只看完整条目集：被截断掉的条目仍在 current_map 里，不算删除。
    let mut deleted: Vec<String> =
        previous.keys().filter(|path| !current_map.contains_key(*path)).cloned().collect();
    deleted.sort();

    RemoteScanPlan {
        enabled: true,
        observed_entries,
        added,
        updated,
        unchanged,
        deleted,
        truncated,
        depth_cut_at,
    }
}

/// 两条元数据是否「变了」：目录属性、大小、修改时间任一不同即视为变化。
fn metadata_changed(previous: &RemoteEntry, current: &RemoteEntry) -> bool {
    previous.is_dir != current.is_dir
        || previous.bytes != current.bytes
        || previous.modified != current.modified
}

/// 记录「开启目标主机文件索引」的审计；关闭状态返回 `None` 且不落库。
///
/// 只在真正开启时调用，避免每次配置读取都产生审计噪音。
pub async fn record_remote_index_enabled(
    database: &Database,
    actor: &str,
    agent_id: &str,
    config: &RemoteIndexConfig,
) -> Result<Option<i64>, TeamserverError> {
    if !config.enabled {
        return Ok(None);
    }
    let namespace = remote_namespace(agent_id);
    let details = AuditDetails {
        agent_id: Some(agent_id.to_owned()),
        command: Some(REMOTE_AUDIT_ACTION_ENABLED.to_owned()),
        parameters: Some(json!({
            "namespace": namespace,
            "max_entries": config.max_entries,
            // 内容抓取不在索引里发生，只能由操作员对候选显式下载。
            "content_fetch": "on_demand_via_file_download",
        })),
        result_status: AuditResultStatus::Success,
    };
    let id = record_operator_action(
        database,
        actor,
        REMOTE_AUDIT_ACTION_ENABLED,
        REMOTE_AUDIT_TARGET_KIND,
        Some(namespace),
        details,
    )
    .await?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按 `dispatch::filesystem::directory` 的格式拼一行明细，避免手写空格出错。
    fn dir_row(modified: &str, is_dir: bool, size: &str, name: &str) -> String {
        let flag = if is_dir { "<DIR>" } else { "" };
        format!("{modified:<17}    {flag:<5}  {size:<12}   {name}")
    }

    fn file(path: &str, bytes: u64, modified: &str) -> RemoteEntry {
        RemoteEntry {
            path: path.to_owned(),
            is_dir: false,
            bytes,
            modified: Some(modified.to_owned()),
        }
    }

    #[test]
    fn default_config_is_disabled_and_capped() {
        let config = RemoteIndexConfig::default();
        assert!(!config.enabled, "§6 要求默认关闭");
        assert_eq!(config.max_entries, REMOTE_MAX_ENTRIES);
        assert_eq!(REMOTE_MAX_ENTRIES, 200_000);
    }

    #[test]
    fn namespace_round_trips_and_accepts_alias() {
        assert_eq!(remote_namespace("CAFE0001"), "remote-fs:CAFE0001");
        assert_eq!(remote_agent_id("remote-fs:CAFE0001"), Some("CAFE0001"));
        assert_eq!(remote_agent_id("remote:CAFE0001"), Some("CAFE0001"));
        assert_eq!(remote_agent_id("repo:demo"), None);
        assert_eq!(remote_agent_id("remote-fs:"), None);
    }

    #[test]
    fn path_depth_counts_parent_directories() {
        assert_eq!(path_depth("C:\\"), 0);
        assert_eq!(path_depth("C:\\Users"), 0);
        assert_eq!(path_depth("C:\\Users\\admin"), 1);
        assert_eq!(path_depth("C:\\Users\\admin\\notes.txt"), 2);
        assert_eq!(path_depth("/etc/passwd"), 1);
        assert_eq!(path_depth("relative.txt"), 0);
    }

    #[test]
    fn parses_plain_dir_listing() {
        let output = [
            " Directory of C:\\Users\\admin".to_owned(),
            String::new(),
            dir_row("02/10/2026  09:15", true, "", "Documents"),
            dir_row("02/10/2026  09:15", false, "2.05 kB", "notes.txt"),
            "               1 File(s)     2.05 kB".to_owned(),
            "               1 Folder(s)".to_owned(),
        ]
        .join("\n");

        let entries = parse_listing(&output, "C:\\Users\\admin");
        assert_eq!(entries.len(), 2, "只应解析出两行条目: {entries:?}");
        assert_eq!(entries[0].path, "C:\\Users\\admin\\Documents");
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].bytes, 0);
        assert_eq!(entries[0].modified.as_deref(), Some("2026-10-02T09:15"));
        assert_eq!(entries[1].path, "C:\\Users\\admin\\notes.txt");
        assert!(!entries[1].is_dir);
        assert_eq!(entries[1].bytes, 2_050, "2.05 kB 按 1000 进制还原");
    }

    #[test]
    fn parses_unicode_names() {
        let output = dir_row("31/12/2025  23:59", false, "999 B", "报告-最终版.docx");
        let entries = parse_listing(&output, "C:\\Users\\admin");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "C:\\Users\\admin\\报告-最终版.docx");
        assert_eq!(entries[0].bytes, 999);
        assert_eq!(entries[0].modified.as_deref(), Some("2025-12-31T23:59"));
    }

    #[test]
    fn parses_list_only_paths() {
        let output = "C:\\tmp\\a.txt\nC:\\tmp\\sub\\b.txt\nNo file or folder was found\n";
        let entries = parse_listing(output, "C:\\tmp");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "C:\\tmp\\a.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].bytes, 0);
        assert!(entries[0].modified.is_none());
    }

    #[test]
    fn ignores_empty_and_summary_output() {
        assert!(parse_listing("", "").is_empty());
        assert!(parse_listing(LISTING_EMPTY_TEXT, "").is_empty());
        assert!(parse_listing("               3 File(s)     1.00 MB", "").is_empty());
        // 列宽漂移（少了一个空格）不应被误判成条目。
        assert!(parse_listing("02/10/2026  09:15   <DIR>    Documents", "").is_empty());
    }

    #[test]
    fn rejects_out_of_range_timestamps() {
        let output = dir_row("32/13/2026  25:61", false, "1 B", "bad.txt");
        assert!(parse_listing(&output, "").is_empty());
    }

    #[test]
    fn byte_count_parsing_matches_display_units() {
        assert_eq!(parse_byte_count("0 B"), Some(0));
        assert_eq!(parse_byte_count("999 B"), Some(999));
        assert_eq!(parse_byte_count("1.00 kB"), Some(1_000));
        assert_eq!(parse_byte_count("1.00 MB"), Some(1_000_000));
        assert_eq!(parse_byte_count("1000.00 TB"), Some(1_000_000_000_000_000));
        assert_eq!(parse_byte_count(""), None);
        assert_eq!(parse_byte_count("1.00 XB"), None);
        assert_eq!(parse_byte_count("-1.00 kB"), None);
    }

    #[test]
    fn disabled_config_produces_no_work() {
        let previous =
            BTreeMap::from([("C:\\a.txt".to_owned(), file("C:\\a.txt", 1, "2026-01-01T00:00"))]);
        let current = vec![
            file("C:\\a.txt", 2, "2026-01-01T00:00"),
            file("C:\\b.txt", 3, "2026-01-01T00:00"),
        ];
        let plan = plan_remote_changes(&previous, &current, &RemoteIndexConfig::default());
        assert!(!plan.enabled);
        assert!(plan.is_empty(), "关闭时不得产生任何动作: {plan:?}");
        assert!(!plan.truncated);
        assert_eq!(plan.observed_entries, 0);
    }

    #[test]
    fn plan_splits_added_updated_unchanged_deleted() {
        let previous = BTreeMap::from([
            ("C:\\keep.txt".to_owned(), file("C:\\keep.txt", 10, "2026-01-01T00:00")),
            ("C:\\grow.txt".to_owned(), file("C:\\grow.txt", 10, "2026-01-01T00:00")),
            ("C:\\gone.txt".to_owned(), file("C:\\gone.txt", 10, "2026-01-01T00:00")),
        ]);
        let current = vec![
            file("C:\\keep.txt", 10, "2026-01-01T00:00"),
            file("C:\\grow.txt", 11, "2026-01-01T00:00"),
            file("C:\\new.txt", 5, "2026-01-02T03:04"),
        ];
        let plan =
            plan_remote_changes(&previous, &current, &RemoteIndexConfig::enabled_with_limit(100));
        assert!(plan.enabled);
        assert_eq!(plan.added.len(), 1);
        assert_eq!(plan.added[0].path, "C:\\new.txt");
        assert_eq!(plan.updated.len(), 1);
        assert_eq!(plan.updated[0].path, "C:\\grow.txt");
        assert_eq!(plan.unchanged, 1);
        assert_eq!(plan.deleted, vec!["C:\\gone.txt".to_owned()]);
        assert!(!plan.truncated);
        assert_eq!(plan.depth_cut_at, None);
        assert_eq!(plan.changed_count(), 2);
    }

    #[test]
    fn truncation_keeps_shallow_paths_and_labels_incomplete() {
        let current = vec![
            file("C:\\deep\\a\\b\\leaf.txt", 1, "2026-01-01T00:00"),
            file("C:\\root.txt", 1, "2026-01-01T00:00"),
            file("C:\\deep\\mid.txt", 1, "2026-01-01T00:00"),
            file("C:\\other.txt", 1, "2026-01-01T00:00"),
            file("C:\\deep\\a\\leaf2.txt", 1, "2026-01-01T00:00"),
        ];
        let plan = plan_remote_changes(
            &BTreeMap::new(),
            &current,
            &RemoteIndexConfig::enabled_with_limit(4),
        );
        assert!(plan.truncated, "超限必须标注不完整");
        assert_eq!(plan.observed_entries, 5);
        assert_eq!(plan.added.len(), 4);
        assert_eq!(plan.depth_cut_at, Some(2), "最后保留的条目在深度 2");
        // 最深的那条被丢掉，其余按路径升序。
        assert!(!plan.added.iter().any(|entry| entry.path == "C:\\deep\\a\\b\\leaf.txt"));
        assert!(plan.added.iter().any(|entry| entry.path == "C:\\root.txt"));
    }

    #[test]
    fn truncation_does_not_report_dropped_entries_as_deleted() {
        let previous = BTreeMap::from([(
            "C:\\deep\\a\\b\\leaf.txt".to_owned(),
            file("C:\\deep\\a\\b\\leaf.txt", 1, "2026-01-01T00:00"),
        )]);
        let current = vec![
            file("C:\\root.txt", 1, "2026-01-01T00:00"),
            file("C:\\deep\\a\\b\\leaf.txt", 1, "2026-01-01T00:00"),
        ];
        let plan =
            plan_remote_changes(&previous, &current, &RemoteIndexConfig::enabled_with_limit(1));
        assert!(plan.truncated);
        assert!(plan.deleted.is_empty(), "被截断不是删除: {:?}", plan.deleted);
    }

    #[test]
    fn list_only_entries_compare_by_path_only() {
        let previous = BTreeMap::from([(
            "C:\\tmp\\a.txt".to_owned(),
            RemoteEntry {
                path: "C:\\tmp\\a.txt".to_owned(),
                is_dir: false,
                bytes: 0,
                modified: None,
            },
        )]);
        let current = vec![RemoteEntry {
            path: "C:\\tmp\\a.txt".to_owned(),
            is_dir: false,
            bytes: 0,
            modified: None,
        }];
        let plan =
            plan_remote_changes(&previous, &current, &RemoteIndexConfig::enabled_with_limit(10));
        assert!(plan.added.is_empty());
        assert!(plan.updated.is_empty());
        assert_eq!(plan.unchanged, 1);
    }

    #[tokio::test]
    async fn enabling_records_audit_and_disabled_does_not() {
        let database = Database::connect_in_memory().await.expect("内存库应可打开");

        let disabled = record_remote_index_enabled(
            &database,
            "operator",
            "CAFE0001",
            &RemoteIndexConfig::default(),
        )
        .await
        .expect("关闭状态不应报错");
        assert_eq!(disabled, None, "关闭状态不落审计");

        let id = record_remote_index_enabled(
            &database,
            "operator",
            "CAFE0001",
            &RemoteIndexConfig::enabled_with_limit(1_000),
        )
        .await
        .expect("开启状态应写审计")
        .expect("应返回审计 id");

        let entries = database
            .audit_log()
            .query_filtered(&crate::database::AuditLogFilter::default(), 100, 0)
            .await
            .expect("查询审计");
        assert_eq!(entries.len(), 1, "只应有一条开启审计");
        let entry = &entries[0];
        assert_eq!(entry.id, Some(id));
        assert_eq!(entry.action, REMOTE_AUDIT_ACTION_ENABLED);
        assert_eq!(entry.target_kind, REMOTE_AUDIT_TARGET_KIND);
        assert_eq!(entry.target_id.as_deref(), Some("remote-fs:CAFE0001"));
        let details = entry.details.as_ref().expect("审计详情");
        assert_eq!(details["parameters"]["max_entries"], 1_000);
        assert_eq!(details["parameters"]["content_fetch"], "on_demand_via_file_download");
    }
}
