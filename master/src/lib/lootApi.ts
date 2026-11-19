// loot（抓取结果）页的纯函数与类型层。
//
// 数据来自 Tauri 命令 `loot_list` / `loot_get_base64` / `loot_save_to_download`，
// 服务端回执是 snake_case 的 JSON（`agent_id`、`file_path`、`size_bytes` 等），
// 页面内部统一转成 camelCase，渲染代码不再关心传输形状。
//
// 本模块不碰 DOM、不碰 Tauri：查询归一、回执容错、类型标签、文件名清洗、
// base64 体积换算、文本 / 十六进制预览全部是可单测的纯函数，
// 用 `node --experimental-strip-types --test` 直接跑。

/** 分页默认条数：与 core 的 DEFAULT_PAGE_LIMIT（50）保持一致。 */
export const DEFAULT_LOOT_PAGE_SIZE = 50;

/** 分页最小条数：服务端会把 0 夹到下限，前端提前对齐。 */
export const MIN_LOOT_PAGE_SIZE = 1;

/** 分页最大条数：与 core 的 MAX_PAGE_LIMIT（200）保持一致，超出会被服务端截断。 */
export const MAX_LOOT_PAGE_SIZE = 200;

/** 文本预览默认读取的字节数：足够看清首行与关键字段，又不会卡住渲染。 */
export const DEFAULT_TEXT_PREVIEW_BYTES = 4096;

/** 十六进制预览默认读取的字节数：512 字节恰好 32 行，抽屉里一屏可读。 */
export const DEFAULT_HEX_PREVIEW_BYTES = 512;

/** 每行十六进制展示的字节数。 */
const HEX_BYTES_PER_LINE = 16;

/** base64 每个分组的字符数。 */
const BASE64_GROUP_CHARS = 4;

/** base64 每个分组解码后的字节数。 */
const BASE64_GROUP_BYTES = 3;

/** 文件名允许的最大字符数：过长的名字在表格与下载目录里都难处理。 */
const MAX_FILE_NAME_CHARS = 120;

/** 文本判定中允许的控制字符比例上限；超过即视为二进制。 */
const MAX_CONTROL_RATIO = 0.3;

/** Windows 文件名非法字符集合；下载目录可能落在任意平台，统一清洗。 */
const ILLEGAL_FILE_CHARS = /[<>:"/\\|?*\u0000-\u001F]/g;

/** 文本类 kind：这类 loot 正文按 UTF-8 直接展示。 */
const TEXT_KINDS: readonly string[] = ["credential", "hash", "note", "text", "log", "keylog"];

/** 图片类 kind：这类 loot 正文按图片预览。 */
const IMAGE_KINDS: readonly string[] = ["screenshot"];

/** 文本类扩展名：无 kind 提示时按名字判断。 */
const TEXT_EXTENSIONS: readonly string[] = [
  "txt",
  "log",
  "json",
  "csv",
  "xml",
  "yaml",
  "yml",
  "ini",
  "conf",
  "sh",
  "ps1",
  "py",
];

/** 图片类扩展名：用于决定是否走 `URL.createObjectURL` 预览。 */
const IMAGE_EXTENSIONS: readonly string[] = ["png", "bmp", "jpg", "jpeg", "gif", "webp"];

/** kind → 中文标签；未知值原样展示，便于发现新类型。 */
const KIND_LABELS: Readonly<Record<string, string>> = {
  screenshot: "截图",
  download: "文件下载",
  credential: "凭据",
  hash: "哈希",
  note: "备注",
  text: "文本",
  log: "日志",
  keylog: "键盘记录",
  clipboard: "剪贴板",
};

/** 单条抓取结果：字段逐条对应服务端 `summarize()` 的输出。 */
export interface LootItem {
  /** 服务端自增主键，越大越新 */
  id: number;
  /** agent 编号，八位大写十六进制（例如 `0000002A`） */
  agentId: string;
  /** 抓取类型标记；服务端按子串过滤，不是精确匹配 */
  kind: string;
  /** 展示名：文件名、凭据用户名或备注标题 */
  name: string;
  /** 原始落地路径；凭据这类没有路径的值为空串 */
  filePath: string;
  /** 正文字节数；服务端统计不到时为 null */
  sizeBytes: number | null;
  /** 捕获时间，UTC RFC 3339 字符串 */
  capturedAt: string;
  /** 正文的磁盘存储路径；内联存储时为 null */
  storagePath: string | null;
  /** 抓取侧附带的上下文对象；缺失时为 null */
  metadata: unknown;
  /** 关联任务号；下载产物从 metadata 摊平到顶层 */
  taskId: string | null;
  /** 内联或落盘任一存在即为 true */
  hasData: boolean;
  /** 正文在数据库内联存储时为 true */
  hasInlineData: boolean;
}

/** 一页抓取结果：total 是全量条数，items 是当前页。 */
export interface LootPage {
  /** 满足过滤条件的总条数 */
  total: number;
  /** 服务端实际采用的每页条数（已 clamp） */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 本页条目，按 id 倒序 */
  items: LootItem[];
}

/** 列表查询参数：字段与 `loot.list` 接受的键一一对应。 */
export interface LootQuery {
  /** 类型过滤，子串包含，大小写不敏感 */
  kind?: string;
  /** agent 编号过滤，接受 `2A` / `0x2A` 两种写法 */
  agentId?: string;
  /** 名称过滤，子串包含 */
  name?: string;
  /** 落地路径过滤，子串包含 */
  filePath?: string;
  /** 捕获时间下界，必须 UTC RFC 3339 且以 Z 结尾 */
  since?: string;
  /** 捕获时间上界，必须 UTC RFC 3339 且以 Z 结尾 */
  until?: string;
  /** 每页条数；缺省用 DEFAULT_LOOT_PAGE_SIZE */
  limit?: number;
  /** 跳过条数；缺省 0 */
  offset?: number;
}

/** 把未知值收窄成对象；数组与 null 都视为无效。 */
function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

/** 取字符串并去空白；非字符串返回空串。 */
function asTrimmedString(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

/** 取可空字符串；空白串归一成 null。 */
function asNullableString(value: unknown): string | null {
  const text = asTrimmedString(value);
  return text.length === 0 ? null : text;
}

/** 取有限整数；数字字符串按十进制解析；其它返回 null。 */
function asInteger(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return Math.trunc(value);
  if (typeof value === "string" && /^-?\d+$/.test(value.trim())) return Number.parseInt(value.trim(), 10);
  return null;
}

/** 取可空整数；负数与非法值都归一成 null。 */
function asNullableCount(value: unknown): number | null {
  const parsed = asInteger(value);
  return parsed === null || parsed < 0 ? null : parsed;
}

/** 每页条数夹到 [MIN, MAX]，非整数向下取整。 */
function clampLimit(value: number): number {
  const size = Number.isFinite(value) ? Math.trunc(value) : DEFAULT_LOOT_PAGE_SIZE;
  return Math.min(MAX_LOOT_PAGE_SIZE, Math.max(MIN_LOOT_PAGE_SIZE, size));
}

/**
 * 把页面查询折成 Tauri 命令参数。
 *
 * 空串与纯空白视为「不过滤」，直接丢弃：服务端会把空串当成有效 LIKE 条件，
 * 结果会被收窄成全空。键名统一用 snake_case，Rust 侧按原名读取。
 */
export function normalizeLootQuery(query: LootQuery): Record<string, unknown> {
  const params: Record<string, unknown> = {};
  const put = (key: string, value: string | undefined): void => {
    const text = typeof value === "string" ? value.trim() : "";
    if (text.length > 0) params[key] = text;
  };
  put("kind", query.kind);
  put("agent_id", query.agentId);
  put("name", query.name);
  put("file_path", query.filePath);
  put("since", query.since);
  put("until", query.until);
  if (query.limit !== undefined) params.limit = clampLimit(query.limit);
  if (query.offset !== undefined) params.offset = Math.max(0, Math.trunc(query.offset) || 0);
  return params;
}

/** 解析单条回执；id 缺失或非数字时返回 null，由调用方丢弃。 */
function parseLootItem(raw: unknown): LootItem | null {
  const record = asRecord(raw);
  if (record === null) return null;
  const id = asInteger(record.id);
  if (id === null || id < 0) return null;
  return {
    id,
    agentId: asTrimmedString(record.agent_id),
    kind: asTrimmedString(record.kind),
    name: asTrimmedString(record.name),
    filePath: asTrimmedString(record.file_path),
    sizeBytes: asNullableCount(record.size_bytes),
    capturedAt: asTrimmedString(record.captured_at),
    storagePath: asNullableString(record.storage_path),
    metadata: record.metadata ?? null,
    taskId: asNullableString(record.task_id),
    hasData: record.has_data === true,
    hasInlineData: record.has_inline_data === true,
  };
}

/**
 * 容错解析 `loot.list` 回执。
 *
 * 坏条目直接丢弃而不是抛错：一条脏数据不应该让整页空白。
 * 分页字段缺失时按服务端默认值补齐，保证 Pager 拿到可用数字。
 */
export function parseLootPage(raw: unknown): LootPage {
  const record = asRecord(raw) ?? {};
  const rawItems = Array.isArray(record.items) ? record.items : [];
  const items = rawItems.map(parseLootItem).filter((item): item is LootItem => item !== null);
  const limit = asInteger(record.limit);
  const offset = asInteger(record.offset);
  const total = asInteger(record.total);
  return {
    total: total === null || total < 0 ? items.length : total,
    limit: limit === null ? DEFAULT_LOOT_PAGE_SIZE : clampLimit(limit),
    offset: offset === null || offset < 0 ? 0 : offset,
    items,
  };
}

/** 取文件名扩展名（小写，不含点）；没有扩展名返回空串。 */
function extensionOf(name: string): string {
  const base = basenameOf(name);
  const index = base.lastIndexOf(".");
  return index <= 0 || index === base.length - 1 ? "" : base.slice(index + 1).toLowerCase();
}

/** 取路径最后一段；同时兼容 `/` 与 `\` 两种分隔符。 */
function basenameOf(path: string): string {
  const parts = path.split(/[\\/]/);
  return (parts[parts.length - 1] ?? "").trim();
}

/** kind 中文标签；未知值原样返回，空值给占位文案。 */
export function kindLabel(kind: string): string {
  const key = kind.trim().toLowerCase();
  if (key.length === 0) return "未知";
  return KIND_LABELS[key] ?? kind.trim();
}

/**
 * 推导下载文件名。
 *
 * 优先级：`name` → `filePath` 的最后一段 → `loot-<id>.bin`。
 * 结果会清洗 Windows 非法字符并截断长度，`fs_util` 还会再兜一层同名去重。
 */
export function lootFileName(item: LootItem): string {
  const candidates = [item.name, basenameOf(item.filePath)];
  for (const candidate of candidates) {
    const cleaned = candidate.replace(ILLEGAL_FILE_CHARS, "_").replace(/\s+/g, " ").trim();
    if (cleaned.length > 0) return cleaned.slice(0, MAX_FILE_NAME_CHARS);
  }
  return `loot-${item.id}.bin`;
}

/** kind 或扩展名命中文本类时返回 true。 */
export function isTextLike(item: LootItem): boolean {
  if (TEXT_KINDS.includes(item.kind.toLowerCase())) return true;
  return TEXT_EXTENSIONS.includes(extensionOf(item.name));
}

/** kind 或扩展名命中图片类时返回 true。 */
export function isImageLike(item: LootItem): boolean {
  if (IMAGE_KINDS.includes(item.kind.toLowerCase())) return true;
  return IMAGE_EXTENSIONS.includes(extensionOf(item.name));
}

/**
 * 按 base64 长度估算解码后的字节数。
 *
 * 公式：`len / 4 * 3` 再减掉尾部 `=` 的数量；空白字符先剔除。
 * 非法字符不报错，只按长度估算，用于表格「大小」列。
 */
export function base64SizeBytes(base64: string): number {
  const clean = base64.replace(/\s+/g, "");
  if (clean.length === 0) return 0;
  const padding = clean.endsWith("==") ? 2 : clean.endsWith("=") ? 1 : 0;
  const size = Math.floor((clean.length * BASE64_GROUP_BYTES) / BASE64_GROUP_CHARS) - padding;
  return Math.max(0, size);
}

/**
 * 判断字节序列是否像 UTF-8 文本。
 *
 * 规则：NUL 直接判二进制；其余控制字符（保留 \t \n \r）占比超过三成判二进制。
 * 空序列按文本处理，便于展示空正文提示。
 */
export function bytesLookLikeText(bytes: Uint8Array): boolean {
  if (bytes.length === 0) return true;
  let control = 0;
  for (const byte of bytes) {
    if (byte === 0) return false;
    const isAllowedWhitespace = byte === 0x09 || byte === 0x0a || byte === 0x0d;
    if (byte < 0x20 && !isAllowedWhitespace) control += 1;
  }
  return control / bytes.length <= MAX_CONTROL_RATIO;
}

/** 截断字节序列；超出上限时保留头部，页面上再提示「已截断」。 */
export function takeBytes(bytes: Uint8Array, maxBytes: number): Uint8Array {
  if (maxBytes <= 0) return new Uint8Array(0);
  return bytes.length <= maxBytes ? bytes : bytes.slice(0, maxBytes);
}

/** 把字节序列按 UTF-8 解码成预览文本，非法序列用替换符兜底。 */
export function textPreview(bytes: Uint8Array, maxBytes = DEFAULT_TEXT_PREVIEW_BYTES): string {
  const slice = takeBytes(bytes, maxBytes);
  return new TextDecoder("utf-8", { fatal: false }).decode(slice);
}

/** 十六进制预览：每行 offset + 16 字节 + ASCII 侧栏，便于对照文件头。 */
export function hexPreview(bytes: Uint8Array, maxBytes = DEFAULT_HEX_PREVIEW_BYTES): string {
  const slice = takeBytes(bytes, maxBytes);
  const lines: string[] = [];
  for (let start = 0; start < slice.length; start += HEX_BYTES_PER_LINE) {
    const chunk = slice.subarray(start, start + HEX_BYTES_PER_LINE);
    const hex = Array.from(chunk, (byte) => byte.toString(16).padStart(2, "0")).join(" ");
    const ascii = Array.from(chunk, (byte) =>
      byte >= 0x20 && byte < 0x7f ? String.fromCharCode(byte) : ".",
    ).join("");
    const offset = start.toString(16).padStart(8, "0");
    lines.push(`${offset}  ${hex.padEnd(HEX_BYTES_PER_LINE * 3 - 1)}  |${ascii}|`);
  }
  return lines.join("\n");
}
