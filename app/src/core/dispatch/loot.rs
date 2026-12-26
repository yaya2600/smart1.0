//! loot 与凭据命令。
//!
//! 对应旧 REST 的 `GET /loot` 与 `GET /loot/{id}`。单进程化之后没有 HTTP
//! 查询串，过滤条件直接从工具参数（JSON）里取；返回形状保持旧 `LootPage`
//! 与 base64 信封不变，前端和 AI 工具无需改判读逻辑。
//!
//! 业务读写收口在 `Core` 的强类型方法（[`Core::loot_list`]、
//! [`Core::loot_get_bytes`]、[`Core::loot_save_to_download`] 等），
//! 本文件的 JSON 路由与 `master` 的 Tauri 命令都只是薄适配层。

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::{Value, json};
use smartlink_core::ai::types::ToolError;
use smartlink_core::database::{LootFilter, LootRecord};

use super::{Core, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT};

/// 凭据在 loot 表里的 `kind` 取值。
///
/// 单进程下凭据不单独建表，靠这个标记从 loot 里分流；
/// 比较时统一忽略大小写，兼容历史写入的大小写不一致。
pub(super) const CREDENTIAL_KIND: &str = "credential";

/// 下载落盘失败时的错误码：读取为空或写入异常。
pub(super) const ERROR_LOOT_DOWNLOAD_FAILED: &str = "LOOT_DOWNLOAD_FAILED";

/// 前端没给文件名时的兜底名；与旧命令层保持一致。
const DEFAULT_SAVE_NAME: &str = "screenshot.bin";

/// 文件名字符清洗后为空时的兜底名；与 `master` 的 `fs_util` 保持同口径。
const SANITIZE_FALLBACK_NAME: &str = "payload.bin";

/// 去重时 `file_stem` 取不到文本所用的兜底词干；与旧 `fs_util` 保持同口径。
const FALLBACK_FILE_STEM: &str = "payload";

/// 文件名最大保留长度（字符数）；超过会让 Windows 路径超限。
const MAX_FILE_NAME_CHARS: usize = 120;

/// 同名文件最多尝试的重命名次数；超过后直接报错，避免死循环。
const MAX_DEDUPE_ATTEMPTS: u32 = 100;

/// loot 落盘失败：读取阶段复用 [`ToolError`]，本地文件系统错误保留旧命令层的原始文案。
#[derive(Debug, thiserror::Error)]
pub enum LootSaveError {
    /// 读取 loot 记录或正文失败。
    #[error("{0}")]
    Loot(#[from] ToolError),
    /// 目标目录不可用、同名去重或写盘失败；显示时不带错误码前缀。
    #[error("{0}")]
    Local(String),
}

/// 单条抓取结果的摘要视图；字段顺序与前端 `LootItem` 的 snake_case 回执一致。
///
/// 原始字节绝不进摘要：一次下载动辄几十 MB，内联会让模型上下文直接爆掉。
#[derive(Debug, Serialize)]
pub struct LootListItem {
    /// 数据库主键；旧记录缺失时序列化为 null。
    pub id: Option<i64>,
    /// 来源 agent 编号，统一八位大写十六进制。
    pub agent_id: String,
    /// 抓取类型标记，例如 `screenshot` / `download` / `credential`。
    pub kind: String,
    /// 展示名。
    pub name: String,
    /// 原始落地路径。
    pub file_path: Option<String>,
    /// 正文字节数。
    pub size_bytes: Option<i64>,
    /// 捕获时间（UTC RFC 3339）。
    pub captured_at: String,
    /// 落盘存储的绝对路径；内联存储时为 null。
    pub storage_path: Option<String>,
    /// 抓取侧附带的上下文对象。
    pub metadata: Option<Value>,
    /// 从 metadata 摊平的任务号，保留 JSON 原值以兼容历史非字符串元数据。
    pub task_id: Option<Value>,
    /// 内联或落盘任一存在即为 true。
    pub has_data: bool,
    /// 正文在库内联存储时为 true。
    pub has_inline_data: bool,
}

impl From<&LootRecord> for LootListItem {
    fn from(record: &LootRecord) -> Self {
        // download 产物把 task_id 存在 metadata 里；工具层按顶层 task_id 找本轮结果，
        // 所以这里额外摊平一份，省得调用方每次自己钻进 metadata。
        let task_id =
            record.metadata.as_ref().and_then(|metadata| metadata.get("task_id")).cloned();
        Self {
            id: record.id,
            agent_id: format!("{:08X}", record.agent_id),
            kind: record.kind.clone(),
            name: record.name.clone(),
            file_path: record.file_path.clone(),
            size_bytes: record.size_bytes,
            captured_at: record.captured_at.clone(),
            storage_path: record.storage_path.clone(),
            metadata: record.metadata.clone(),
            task_id,
            has_data: record.data.is_some() || record.storage_path.is_some(),
            has_inline_data: record.data.is_some(),
        }
    }
}

/// 分页列表回执；序列化形状与旧 `LootPage` 一致。
#[derive(Debug, Serialize)]
pub struct LootPage {
    /// 满足过滤条件的总条数。
    pub total: i64,
    /// 实际采用的每页条数（已夹紧）。
    pub limit: u32,
    /// 本页跳过的条数。
    pub offset: u32,
    /// 当前页条目，按主键倒序。
    pub items: Vec<LootListItem>,
}

/// 凭据摘要；字段顺序与旧 `CredentialSummary` 一致。
#[derive(Debug, Serialize)]
pub struct CredentialSummary {
    /// 数据库主键；缺失时按 0 回显。
    pub id: i64,
    /// 来源 agent 编号，八位大写十六进制。
    pub agent_id: String,
    /// 凭据展示名。
    pub name: String,
    /// 捕获时间（UTC RFC 3339）。
    pub captured_at: String,
    /// 抓取侧记录的操作员。
    pub operator: Option<String>,
    /// 抓取侧记录的命令行。
    pub command_line: Option<String>,
    /// 关联任务号。
    pub task_id: Option<String>,
    /// 凭据匹配模式。
    pub pattern: Option<String>,
    /// 内联正文按 UTF-8 还原；落盘型凭据不在此回正文。
    pub content: Option<String>,
    /// 原始 metadata 对象。
    pub metadata: Option<Value>,
}

/// 凭据分页回执；序列化形状与 `loot.list` 的分页信封一致，只是条目换成凭据摘要。
#[derive(Debug, Serialize)]
pub struct CredentialPage {
    /// 满足过滤条件的总条数。
    pub total: i64,
    /// 实际采用的每页条数（已夹紧）。
    pub limit: u32,
    /// 本页跳过的条数。
    pub offset: u32,
    /// 当前页凭据摘要。
    pub items: Vec<CredentialSummary>,
}

/// base64 信封：`loot.show` / `loot.download` 旧的线协议形状保持不变。
#[derive(Debug, Serialize)]
struct LootBytesEnvelope {
    /// 固定为 `base64`。
    encoding: &'static str,
    /// 正文的 base64 编码。
    data: String,
}

/// `loot.list` / `loot.show` / `loot.download` 的分发入口。
///
/// 命令名不匹配时返回 `None`，交给分发层下一个业务域。只负责参数解析与结果序列化，
/// 真正的业务读写全部委托给 `Core` 的强类型方法。
pub(super) async fn handle(
    core: &Core,
    command: &str,
    params: &Value,
) -> Option<Result<Value, ToolError>> {
    let out = match command {
        "loot.list" => list(core, params).await,
        // 旧会话层把 show 与 download 都映射到同一个 `GET /loot/{id}`，
        // 且强制走 base64 信封。这里保持同一行为，不引入第二种形状。
        "loot.show" | "loot.download" => read(core, params).await,
        // 凭据是 `kind = "credential"` 的 loot 子集；单进程下不再单开一张表，
        // 只在查询侧固定 kind，写入路径仍走 loot 落库。
        "credential.list" => list_credentials(core, params).await,
        "credential.show" => show_credential(core, params).await,
        // 外部工具回灌：写入前先补一条合成 agent，再落 loot。
        "credential.create" => super::credentials::create(core, params).await,
        _ => return None,
    };
    Some(out)
}

/// 读取可选字符串参数；缺省或类型不符时视为「不过滤」。
fn param_opt_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// 读取可选整数参数（同时接受 JSON 数字与数字字符串）。
///
/// 旧前端把 `limit` / `offset` 当字符串传过，这里统一吃下，避免同一语义
/// 因序列化差异被拒。
pub(super) fn param_opt_u32(params: &Value, key: &str) -> Option<u32> {
    let value = params.get(key)?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    value.as_str().and_then(|text| text.trim().parse::<u32>().ok())
}

/// 十六进制 `u32` 解析：允许可选 `0x` 前缀，空串与非法字符返回 `None`。
///
/// 与旧 teamserver 的 `parse_hex_u32` 同口径，agent id 走这条路径。
fn parse_hex_u32(value: &str) -> Option<u32> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits =
        trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(digits, 16).ok()
}

/// 解析 agent 过滤参数并转成统一错误文案。
fn parse_agent_filter(raw: &str) -> Result<u32, ToolError> {
    parse_hex_u32(raw)
        .ok_or_else(|| ToolError::invalid(format!("agent id `{raw}` 不是合法十六进制")))
}

/// 时间过滤值清洗：空串视为「不过滤」，其余原样下推到 SQL。
///
/// `captured_at` 在库里存的是 UTC RFC 3339 字符串，SQL 走字符串比较，
/// 因此调用方必须给 `Z` 结尾的 UTC 时间。旧实现用 `time` crate 把带时区
/// 偏移的输入归一到 UTC；单机工具调用不会产生这种输入，这里不做二次
/// 归一，避免为此多引一个依赖。
fn normalize_timestamp_filter(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(ToOwned::to_owned)
}

/// 把工具参数折成 [`LootFilter`]。
///
/// `loot.list` 与 `loot.query` 共用同一套字段语义：文本字段一律子串包含，
/// `agent_id` 走十六进制解析，时间字段按 UTC 字符串比较。
pub(super) fn build_loot_filter(params: &Value) -> Result<LootFilter, ToolError> {
    let agent_filter = param_opt_str(params, "agent_id").map(parse_agent_filter).transpose()?;

    // 旧 REST 的每个文本过滤都是「子串包含」而非精确匹配，保持原样。
    Ok(LootFilter {
        kind_contains: param_opt_str(params, "kind").map(ToOwned::to_owned),
        agent_id: agent_filter,
        name_contains: param_opt_str(params, "name").map(ToOwned::to_owned),
        file_path_contains: param_opt_str(params, "file_path").map(ToOwned::to_owned),
        operator_contains: param_opt_str(params, "operator").map(ToOwned::to_owned),
        command_contains: param_opt_str(params, "command").map(ToOwned::to_owned),
        since: normalize_timestamp_filter(param_opt_str(params, "since")),
        until: normalize_timestamp_filter(param_opt_str(params, "until")),
        ..LootFilter::default()
    })
}

/// 归一化分页窗口：limit 缺省取默认值并夹紧到 `[1, MAX_PAGE_LIMIT]`，offset 缺省 0。
pub(super) fn normalize_page_window(limit: Option<u32>, offset: Option<u32>) -> (u32, u32) {
    // limit 未给时取默认值；给了也夹到上限，防止一次拉爆内存。
    let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
    (limit, offset.unwrap_or(0))
}

/// 把强类型结果序列化成工具协议要求的 JSON；失败只可能来自结构实现错误。
pub(super) fn to_json_value<T: Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value)
        .map_err(|error| ToolError::api("SERIALIZE_ERROR", format!("序列化结果失败：{error}")))
}

/// 按旧 `LootQuery` 的口径分页列出 loot：解析参数后调用强类型服务。
async fn list(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let filter = build_loot_filter(params)?;
    let page = core
        .loot_list(&filter, param_opt_u32(params, "limit"), param_opt_u32(params, "offset"))
        .await?;
    to_json_value(&page)
}

/// 读取单条 loot 的原始字节，按旧会话协议回 base64 信封。
async fn read(core: &Core, params: &Value) -> Result<Value, ToolError> {
    // id 在旧协议里是字符串；直接调用方可能给 JSON 数字，两种都吃。
    let id = parse_read_id(params)?;

    let bytes = core.loot_get_bytes(id).await?;
    to_json_value(&LootBytesEnvelope { encoding: "base64", data: BASE64.encode(bytes) })
}

/// 解析 `loot.show` / `loot.download` 的 `id`：缺键报统一文案，数字与数字字符串都接受。
fn parse_read_id(params: &Value) -> Result<i64, ToolError> {
    params
        .get("id")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        })
        .ok_or_else(|| ToolError::invalid("缺少整数参数 `id`"))
}

/// 把单条 loot 记录压成 AI 可读摘要。
///
/// 原始字节绝不进 JSON：一次下载动辄几十 MB，内联会让模型上下文直接爆掉。
/// 需要正文时由 `CoreDispatch::read_loot` 按 id 单独取。
pub(super) fn summarize(record: &LootRecord) -> LootListItem {
    LootListItem::from(record)
}

/// 读取可选文件名并按清洗规则落盘，成功返回 `(最终路径, 字节数)`。
///
/// 落盘前要求正文非空；空内容返回 `LOOT_DOWNLOAD_FAILED`，与旧批量/下载命令口径一致。
pub(super) async fn save_loot_file_checked(
    core: &Core,
    id: i64,
    dir: &Path,
    filename: Option<&str>,
) -> Result<(PathBuf, usize), LootSaveError> {
    let bytes = core.loot_get_bytes(id).await?;
    if bytes.is_empty() {
        return Err(
            ToolError::api(ERROR_LOOT_DOWNLOAD_FAILED, format!("loot {id} 内容为空")).into()
        );
    }
    let target = write_saved_bytes(dir, filename, &bytes)?;
    Ok((target, bytes.len()))
}

/// 文件名校验：去首尾空白，空串回落默认名。
///
/// 与旧命令层 `resolve_save_name` 同口径，避免把空字符串当成落盘名。
pub(super) fn resolve_save_name(name: Option<&str>) -> String {
    name.map(str::trim)
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or(DEFAULT_SAVE_NAME)
        .to_owned()
}

/// 清洗文件名：Windows 非法字符与控制字符替换成下划线，去首尾空白与点，再按字符截断。
///
/// 规则与 `master/src-tauri/src/fs_util.rs` 的 `sanitize_download_name` 保持同口径；
/// 两份代码分属不同 crate，不能在 L5 反向依赖，因此这里保留一份最小实现。
fn sanitize_file_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let mapped = match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        cleaned.push(mapped);
    }
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return SANITIZE_FALLBACK_NAME.to_owned();
    }
    // 按字符截断，避免把 UTF-8 多字节序列切断。
    let truncated: String = cleaned.chars().take(MAX_FILE_NAME_CHARS).collect();
    if truncated.is_empty() { SANITIZE_FALLBACK_NAME.to_owned() } else { truncated }
}

/// 在目录内为文件名找一个不冲突的落盘路径：`name.ext` → `name (1).ext`。
fn dedupe_path(dir: &Path, file_name: &str) -> Result<PathBuf, LootSaveError> {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or(FALLBACK_FILE_STEM);
    let ext = path.extension().and_then(|value| value.to_str()).unwrap_or("");
    for index in 1..=MAX_DEDUPE_ATTEMPTS {
        let next_name = if ext.is_empty() {
            format!("{stem} ({index})")
        } else {
            format!("{stem} ({index}).{ext}")
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(LootSaveError::Local(format!("too many files with the same name in {}", dir.display())))
}

/// 清洗文件名、同名去重并写入目标目录，返回最终落盘路径。
fn write_saved_bytes(
    dir: &Path,
    filename: Option<&str>,
    bytes: &[u8],
) -> Result<PathBuf, LootSaveError> {
    if !dir.is_dir() {
        return Err(LootSaveError::Local(format!("目标目录不存在或不是目录：{}", dir.display())));
    }
    let target = dedupe_path(dir, &sanitize_file_name(&resolve_save_name(filename)))?;
    std::fs::write(&target, bytes).map_err(|error| {
        LootSaveError::Local(format!("failed to write {}: {error}", target.display()))
    })?;
    Ok(target)
}

impl Core {
    /// 把列表页的 `kind` / `agent_id` 参数折成强类型过滤条件。
    ///
    /// `agent_id` 走十六进制解析（允许 `0x` 前缀），非法值报 `INVALID_ARGS`。
    pub fn loot_list_filter(
        kind: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<LootFilter, ToolError> {
        let agent_filter = agent_id.map(parse_agent_filter).transpose()?;
        Ok(LootFilter {
            kind_contains: kind.map(ToOwned::to_owned),
            agent_id: agent_filter,
            ..LootFilter::default()
        })
    }

    /// 分页列出抓取结果；过滤条件已强类型化，分页缺省值与上限在此统一归一。
    pub async fn loot_list(
        &self,
        filter: &LootFilter,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<LootPage, ToolError> {
        let (limit, offset) = normalize_page_window(limit, offset);

        let repository = self.db.loot();
        let total = repository
            .count_filtered(filter)
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("统计 loot 失败：{error}")))?;
        let records = repository
            .query_filtered(filter, i64::from(limit), i64::from(offset))
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("查询 loot 失败：{error}")))?;

        Ok(LootPage { total, limit, offset, items: records.iter().map(summarize).collect() })
    }

    /// 读取单条抓取结果的原始字节（落盘记录读盘，内联记录取 `data`）。
    pub async fn loot_get_bytes(&self, id: i64) -> Result<Vec<u8>, ToolError> {
        self.read_loot_bytes(id).await
    }

    /// 把单条 loot 落盘到指定下载目录，返回最终绝对路径；空内容按下载失败报错。
    pub async fn loot_save_to_download(
        &self,
        id: i64,
        dir: &Path,
        filename: Option<&str>,
    ) -> Result<PathBuf, LootSaveError> {
        let (target, size_bytes) = save_loot_file_checked(self, id, dir, filename).await?;
        tracing::info!(
            loot_id = id,
            size_bytes,
            path = %target.display(),
            "loot 已保存到本地下载目录"
        );
        Ok(target)
    }

    /// 把单条 loot 落盘到指定本地目录（与下载命令不同，空内容也按原样写入空文件）。
    pub async fn loot_save_to_dir(
        &self,
        id: i64,
        dir: &Path,
        filename: Option<&str>,
    ) -> Result<PathBuf, LootSaveError> {
        let bytes = self.loot_get_bytes(id).await?;
        let target = write_saved_bytes(dir, filename, &bytes)?;
        tracing::info!(
            loot_id = id,
            size_bytes = bytes.len(),
            path = %target.display(),
            "loot 已保存到指定目录"
        );
        Ok(target)
    }

    /// 按过滤条件分页列出凭据（调用方传入带 `kind_exact = credential` 的过滤条件）。
    ///
    /// `kind_exact` 已在 SQL 侧过滤；输出前再兜一层，防止历史脏数据混进凭据视图。
    pub async fn credential_list(
        &self,
        filter: &LootFilter,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<CredentialPage, ToolError> {
        let (limit, offset) = normalize_page_window(limit, offset);

        let repository = self.db.loot();
        let total = repository
            .count_filtered(filter)
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("统计凭据失败：{error}")))?;
        let records = repository
            .query_filtered(filter, i64::from(limit), i64::from(offset))
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("查询凭据失败：{error}")))?;

        let items = records.iter().filter_map(credential_summary).collect();
        Ok(CredentialPage { total, limit, offset, items })
    }

    /// 读取单条凭据详情；不存在或 kind 不符合都按凭据不存在处理。
    pub async fn credential_show(&self, id: i64) -> Result<CredentialSummary, ToolError> {
        let record = self
            .db
            .loot()
            .get(id)
            .await
            .map_err(|error| ToolError::api("DB_ERROR", format!("读取凭据 {id} 失败：{error}")))?
            .filter(|record| record.kind.eq_ignore_ascii_case(CREDENTIAL_KIND))
            .ok_or_else(|| ToolError::not_found(format!("凭据 {id} 不存在")))?;
        credential_summary(&record).ok_or_else(|| ToolError::not_found(format!("凭据 {id} 不存在")))
    }
}

/// 按类型与 agent 分页列出 loot，供 AI 工具回读截图等结果。
pub(super) async fn list_for_tool(
    core: &Core,
    kind: &str,
    agent_id: &str,
    limit: u32,
) -> Result<Value, ToolError> {
    let kind = kind.trim();
    let agent_text = agent_id.trim();

    let filter = LootFilter {
        // 空字符串代表「不按这个维度过滤」，不能当成匹配空 kind。
        kind_exact: (!kind.is_empty()).then(|| kind.to_owned()),
        agent_id: if agent_text.is_empty() {
            None
        } else {
            Some(smartlink_core::parse_agent_id(agent_text).map_err(|error| {
                ToolError::invalid(format!("agent id `{agent_text}` 无效：{error}"))
            })?)
        },
        ..LootFilter::default()
    };

    // limit=0 表示调用方没给；给了也要夹到上限，防止一次拉爆内存。
    let effective_limit = if limit == 0 { DEFAULT_PAGE_LIMIT } else { limit.min(MAX_PAGE_LIMIT) };
    let page = core.loot_list(&filter, Some(effective_limit), Some(0)).await?;

    Ok(json!({
        "items": page.items,
        "total": page.total,
        "limit": page.limit,
    }))
}

/// 按旧 `CredentialQuery` 的口径分页列出凭据。
async fn list_credentials(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let agent_filter = param_opt_str(params, "agent_id").map(parse_agent_filter).transpose()?;

    // 凭据视图固定 kind，其余过滤维度与 loot 列表同口径。
    let filter = LootFilter {
        kind_exact: Some(CREDENTIAL_KIND.to_owned()),
        agent_id: agent_filter,
        name_contains: param_opt_str(params, "name").map(ToOwned::to_owned),
        operator_contains: param_opt_str(params, "operator").map(ToOwned::to_owned),
        command_contains: param_opt_str(params, "command").map(ToOwned::to_owned),
        pattern_contains: param_opt_str(params, "pattern").map(ToOwned::to_owned),
        since: normalize_timestamp_filter(param_opt_str(params, "since")),
        until: normalize_timestamp_filter(param_opt_str(params, "until")),
        ..LootFilter::default()
    };

    let page = core
        .credential_list(&filter, param_opt_u32(params, "limit"), param_opt_u32(params, "offset"))
        .await?;
    to_json_value(&page)
}

/// 读取单条凭据详情。
async fn show_credential(core: &Core, params: &Value) -> Result<Value, ToolError> {
    let id = parse_loot_id(params)?;
    let summary = core.credential_show(id).await?;
    to_json_value(&summary)
}

/// 解析 `credential.show` 的 `id`：数字与数字字符串都接受。
pub(super) fn parse_loot_id(params: &Value) -> Result<i64, ToolError> {
    let value = params.get("id").ok_or_else(|| ToolError::invalid("缺少参数 `id`"))?;
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse::<i64>().ok()))
        .ok_or_else(|| ToolError::invalid("参数 `id` 必须是整数"))
}

/// 凭据摘要：字段顺序与旧 `CredentialSummary` 一致。
///
/// `content` 只在内联数据存在时回正文；落盘型凭据不在这里读盘，
/// 需要原文时按 id 走 loot 的下载通道，避免列表把大块内容拖进上下文。
fn credential_summary(record: &LootRecord) -> Option<CredentialSummary> {
    if !record.kind.eq_ignore_ascii_case(CREDENTIAL_KIND) {
        return None;
    }
    let (operator, command_line, task_id) = loot_context_fields(record.metadata.as_ref());
    Some(CredentialSummary {
        id: record.id.unwrap_or_default(),
        agent_id: format!("{:08X}", record.agent_id),
        name: record.name.clone(),
        captured_at: record.captured_at.clone(),
        operator,
        command_line,
        task_id,
        pattern: metadata_string_field(record.metadata.as_ref(), "pattern"),
        content: record.data.as_deref().map(|data| String::from_utf8_lossy(data).into_owned()),
        metadata: record.metadata.clone(),
    })
}

/// 从 loot metadata 里摊平操作员、命令行与任务号。
///
/// 这三项由抓取侧写入 `metadata`，旧 REST 在凭据视图里提到顶层，
/// 这里保持同一形状，前端不用为凭据另写一套取值逻辑。
fn loot_context_fields(
    metadata: Option<&Value>,
) -> (Option<String>, Option<String>, Option<String>) {
    let object = metadata.and_then(Value::as_object);
    let operator = object
        .and_then(|value| value.get("operator"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let command_line = object
        .and_then(|value| value.get("command_line"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let task_id = object
        .and_then(|value| value.get("task_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    (operator, command_line, task_id)
}

/// 读取 metadata 里的字符串字段；缺失或类型不符时返回 `None`。
fn metadata_string_field(metadata: Option<&Value>, key: &str) -> Option<String> {
    metadata
        .and_then(Value::as_object)
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use smartlink_core::database::{LootFilter, LootRecord};

    use super::Core;
    use super::{
        DEFAULT_SAVE_NAME, credential_summary, loot_context_fields, metadata_string_field,
        normalize_page_window, normalize_timestamp_filter, param_opt_str, param_opt_u32,
        parse_hex_u32, parse_loot_id, resolve_save_name, sanitize_file_name, summarize,
        write_saved_bytes,
    };

    /// 构造字段齐全的凭据记录；用例只改自己关心的字段。
    fn sample_loot_record() -> LootRecord {
        LootRecord {
            id: Some(11),
            agent_id: 0x2A,
            kind: "credential".to_owned(),
            name: "CORP\\jdoe".to_owned(),
            file_path: Some("C:/Windows/Temp/lsass.dmp".to_owned()),
            size_bytes: Some(6),
            captured_at: "2026-11-15T00:00:00Z".to_owned(),
            data: Some(b"secret".to_vec()),
            storage_path: None,
            metadata: Some(json!({
                "operator": "local",
                "command_line": "lsass",
                "task_id": "0000002A",
                "pattern": "password",
            })),
        }
    }

    /// 时间过滤只做去空白与空串折叠，不做时区归一。
    #[test]
    fn normalize_timestamp_filter_trims_and_drops_blank() {
        assert!(normalize_timestamp_filter(None).is_none());
        assert!(normalize_timestamp_filter(Some("")).is_none());
        assert!(normalize_timestamp_filter(Some("   ")).is_none());
        assert_eq!(
            normalize_timestamp_filter(Some(" 2026-11-15T00:00:00Z ")),
            Some("2026-11-15T00:00:00Z".to_owned())
        );
    }

    /// 数字与数字字符串都接受，负数保留符号。
    #[test]
    fn parse_loot_id_accepts_numbers_and_numeric_strings() {
        assert_eq!(parse_loot_id(&json!({ "id": 11 })).unwrap(), 11);
        assert_eq!(parse_loot_id(&json!({ "id": " 11 " })).unwrap(), 11);
        assert_eq!(parse_loot_id(&json!({ "id": -3 })).unwrap(), -3);
    }

    /// 缺键、浮点、布尔、null 与纯文本都按参数错误拒绝。
    #[test]
    fn parse_loot_id_rejects_missing_and_non_integer_values() {
        for params in [
            json!({}),
            json!({ "id": 1.5 }),
            json!({ "id": true }),
            json!({ "id": null }),
            json!({ "id": "abc" }),
            json!({ "id": "3.0" }),
        ] {
            let error = parse_loot_id(&params).unwrap_err();
            assert_eq!(error.code, "INVALID_ARGS");
        }
        assert!(parse_loot_id(&json!({})).unwrap_err().message.contains("`id`"));
    }

    /// 非凭据 kind 不进凭据视图；kind 比较忽略大小写。
    #[test]
    fn credential_summary_filters_by_kind_case_insensitively() {
        let mut record = sample_loot_record();
        record.kind = "screenshot".to_owned();
        assert!(credential_summary(&record).is_none());

        record.kind = "CREDENTIAL".to_owned();
        assert!(credential_summary(&record).is_some());
    }

    /// 凭据摘要摊平 metadata 里的归属字段，内联正文按 UTF-8 还原。
    #[test]
    fn credential_summary_flattens_context_and_content() {
        let summary =
            serde_json::to_value(credential_summary(&sample_loot_record()).unwrap()).unwrap();
        assert_eq!(summary["id"], json!(11));
        assert_eq!(summary["agent_id"], json!("0000002A"));
        assert_eq!(summary["name"], json!("CORP\\jdoe"));
        assert_eq!(summary["captured_at"], json!("2026-11-15T00:00:00Z"));
        assert_eq!(summary["operator"], json!("local"));
        assert_eq!(summary["command_line"], json!("lsass"));
        assert_eq!(summary["task_id"], json!("0000002A"));
        assert_eq!(summary["pattern"], json!("password"));
        assert_eq!(summary["content"], json!("secret"));
        assert_eq!(summary["metadata"]["operator"], json!("local"));
    }

    /// 落盘型凭据不回正文，列表不把大块内容拖进模型上下文。
    #[test]
    fn credential_summary_omits_content_for_disk_backed_record() {
        let mut record = sample_loot_record();
        record.data = None;
        record.storage_path = Some("C:/loot/11.bin".to_owned());
        let summary = serde_json::to_value(credential_summary(&record).unwrap()).unwrap();
        assert_eq!(summary["content"], Value::Null);
        assert_eq!(summary["id"], json!(11));
    }

    /// metadata 缺失、非对象或字段类型不符时，归属字段一律折成 None。
    #[test]
    fn loot_context_fields_ignores_wrong_types() {
        assert_eq!(loot_context_fields(None), (None, None, None));
        assert_eq!(loot_context_fields(Some(&json!([1, 2]))), (None, None, None));

        let mixed = json!({ "operator": 7, "command_line": "cmd", "task_id": null });
        let (operator, command_line, task_id) = loot_context_fields(Some(&mixed));
        assert!(operator.is_none());
        assert_eq!(command_line.as_deref(), Some("cmd"));
        assert!(task_id.is_none());
    }

    /// 单字段读取只认字符串；缺键或类型不符都返回 None。
    #[test]
    fn metadata_string_field_returns_none_for_absent_or_non_string() {
        assert!(metadata_string_field(None, "pattern").is_none());
        assert!(metadata_string_field(Some(&json!([1, 2])), "pattern").is_none());
        assert!(metadata_string_field(Some(&json!({})), "pattern").is_none());
        assert!(metadata_string_field(Some(&json!({ "pattern": 5 })), "pattern").is_none());
        assert_eq!(
            metadata_string_field(Some(&json!({ "pattern": "p" })), "pattern").as_deref(),
            Some("p")
        );
    }

    /// 摘要不内联原始字节，只回两个布尔，并把 metadata 里的 task_id 摊到顶层。
    #[test]
    fn summarize_exposes_data_flags_and_flattens_task_id() {
        let mut record = sample_loot_record();

        // 内联数据：两份布尔都为 true。
        let summary = serde_json::to_value(summarize(&record)).unwrap();
        assert_eq!(summary["id"], json!(11));
        assert_eq!(summary["agent_id"], json!("0000002A"));
        assert_eq!(summary["kind"], json!("credential"));
        assert_eq!(summary["file_path"], json!("C:/Windows/Temp/lsass.dmp"));
        assert_eq!(summary["size_bytes"], json!(6));
        assert_eq!(summary["task_id"], json!("0000002A"));
        assert_eq!(summary["has_data"], json!(true));
        assert_eq!(summary["has_inline_data"], json!(true));
        assert_eq!(summary["metadata"]["pattern"], json!("password"));

        // 落盘型：data 为空但 storage_path 有值，只算「有正文」。
        record.data = None;
        record.storage_path = Some("C:/loot/11.bin".to_owned());
        let disk = serde_json::to_value(summarize(&record)).unwrap();
        assert_eq!(disk["has_data"], json!(true));
        assert_eq!(disk["has_inline_data"], json!(false));
        assert_eq!(disk["storage_path"], json!("C:/loot/11.bin"));

        // 两者都空且没有 metadata：has_data 为 false，task_id 折成 null。
        record.storage_path = None;
        record.metadata = None;
        let empty = serde_json::to_value(summarize(&record)).unwrap();
        assert_eq!(empty["has_data"], json!(false));
        assert_eq!(empty["task_id"], Value::Null);
    }

    /// 本文件的参数解析副本与 jobs 侧同口径，防止两处实现漂移。
    #[test]
    fn param_helpers_share_job_side_semantics() {
        assert_eq!(parse_hex_u32(" 0x2a "), Some(0x2A));
        assert_eq!(parse_hex_u32("0x"), None);
        assert_eq!(param_opt_str(&json!({ "k": "v" }), "k"), Some("v"));
        assert_eq!(param_opt_str(&json!({ "k": 1 }), "k"), None);
        assert_eq!(param_opt_u32(&json!({ "k": " 42 " }), "k"), Some(42));
        assert_eq!(param_opt_u32(&json!({ "k": -1 }), "k"), None);
    }

    /// 强类型过滤构造与 JSON 路径同口径：十六进制解析成功，非法值报参数错误。
    #[test]
    fn loot_list_filter_parses_agent_id_and_kind() {
        let filter = Core::loot_list_filter(Some("screenshot"), Some("0x2a")).unwrap();
        assert_eq!(filter.kind_contains.as_deref(), Some("screenshot"));
        assert_eq!(filter.agent_id, Some(0x2A));

        let empty = Core::loot_list_filter(None, None).unwrap();
        assert!(empty.kind_contains.is_none());
        assert!(empty.agent_id.is_none());

        let error = Core::loot_list_filter(None, Some("zz")).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGS");
        assert!(error.message.contains("zz"));
    }

    /// 分页窗口归一：缺省取默认值，越界夹紧，offset 缺省为 0。
    #[test]
    fn normalize_page_window_clamps_limit_and_defaults_offset() {
        let (limit, offset) = normalize_page_window(None, None);
        assert_eq!(limit, super::DEFAULT_PAGE_LIMIT);
        assert_eq!(offset, 0);

        let (limit, offset) = normalize_page_window(Some(0), Some(7));
        assert_eq!(limit, 1);
        assert_eq!(offset, 7);

        let (limit, _) = normalize_page_window(Some(u32::MAX), None);
        assert_eq!(limit, super::MAX_PAGE_LIMIT);
    }

    /// 文件名清洗规则与旧命令层一致：非法字符替换、去点、空串回落。
    #[test]
    fn sanitize_file_name_matches_legacy_rules() {
        assert_eq!(sanitize_file_name("../a<b>:c?.bin"), "_a_b__c_.bin");
        assert_eq!(sanitize_file_name("..."), "payload.bin");
        assert_eq!(sanitize_file_name("   "), "payload.bin");
        let long = "中".repeat(super::MAX_FILE_NAME_CHARS * 2);
        assert_eq!(sanitize_file_name(&long).chars().count(), super::MAX_FILE_NAME_CHARS);
    }

    /// 文件名缺省、空白与两侧空白三种输入都要得到可用的落盘名。
    #[test]
    fn resolve_save_name_falls_back() {
        assert_eq!(resolve_save_name(None), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some("   ")), DEFAULT_SAVE_NAME);
        assert_eq!(resolve_save_name(Some(" shot.bmp ")), "shot.bmp");
    }

    /// 落盘会做文件名清洗与同名去重，返回路径即最终写入位置。
    #[test]
    fn write_saved_bytes_sanitizes_and_dedupes() {
        let dir = unique_temp_dir();
        std::fs::create_dir_all(&dir).expect("创建临时目录失败");

        let first = write_saved_bytes(&dir, Some("a:b?.bin"), b"one").expect("首次落盘失败");
        assert_eq!(first.file_name().and_then(|name| name.to_str()), Some("a_b_.bin"));
        assert_eq!(std::fs::read(&first).expect("读取落盘文件失败"), b"one");

        let second = write_saved_bytes(&dir, Some("a:b?.bin"), b"two").expect("同名落盘失败");
        assert_eq!(second.file_name().and_then(|name| name.to_str()), Some("a_b_ (1).bin"));
        assert_eq!(std::fs::read(&second).expect("读取落盘文件失败"), b"two");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 目标目录不存在时立即报错，不静默创建意外路径。
    #[test]
    fn write_saved_bytes_rejects_missing_dir() {
        let missing = unique_temp_dir().join("does-not-exist");
        let error = write_saved_bytes(&missing, Some("a.bin"), b"x").unwrap_err();
        assert!(error.to_string().contains("不存在"), "错误信息应说明目录不存在：{error}");
    }

    /// 生成的测试临时目录按进程号与纳秒隔离，避免并行测试互踩。
    fn unique_temp_dir() -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("smartlink-loot-{}-{nanos}", std::process::id()))
    }

    /// 空库上的强类型列表返回统一分页信封，limit 已归一。
    #[tokio::test]
    async fn loot_list_returns_empty_page_on_fresh_core() {
        let core = Core::new_for_test().await;
        let page =
            core.loot_list(&LootFilter::default(), None, None).await.expect("空库列表必须成功");
        assert_eq!(page.total, 0);
        assert_eq!(page.limit, super::DEFAULT_PAGE_LIMIT);
        assert_eq!(page.offset, 0);
        assert!(page.items.is_empty());
    }

    /// 强类型删除与读取对不存在的 id 给出兼容的错误码与文案。
    #[tokio::test]
    async fn loot_delete_and_get_bytes_report_missing_id() {
        let core = Core::new_for_test().await;

        let error = core.loot_get_bytes(99).await.expect_err("不存在的 loot 必须报错");
        assert_eq!(error.code, "NOT_FOUND");
        assert_eq!(error.message, "loot 99 不存在");

        let error = core.loot_delete(99).await.expect_err("不存在的 loot 必须报错");
        assert_eq!(error.code, "NOT_FOUND");
        assert_eq!(error.message, "loot 99 不存在");
    }
}
