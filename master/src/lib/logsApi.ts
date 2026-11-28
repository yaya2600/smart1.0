// 运行日志页的纯函数与类型：级别识别 / 过滤 / 裁剪 / 跨块半行拼接。
//
// 日志文件来自 core 的 tracing 文件层：默认 JSON 格式，每行形如
//   {"timestamp":"...","level":"INFO","fields":{"message":"..."},...}
// 调试构建或 Pretty 格式时是普通文本行（`2026-... INFO ...`）。
// 因此级别识别必须先解析 JSON 的 "level" 字段，再回退到整行文本扫描。
//
// 本模块不碰 DOM 与 Tauri：页面只负责轮询和渲染，文本处理全部在这里，
// 方便用 node --experimental-strip-types --test 直接跑单测。

/** 日志级别：与 tracing 的五个级别一致；无法识别时归入 OTHER。 */
export type LogLevel = "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE" | "OTHER";

/** 级别筛选值：ALL 表示不过滤。 */
export type LevelFilter = LogLevel | "ALL";

/** 日志文件列表项：与后端 logs_list 返回的一行对应。 */
export interface LogFileEntry {
  /** 纯文件名（含扩展名），可直接传给 logs_tail。 */
  name: string;
  /** 文件字节大小，用于页脚展示。 */
  size: number;
  /** 最后修改时间（Unix 毫秒），列表按它倒序。 */
  modifiedMs: number;
}

/** 增量读取结果：与后端 logs_tail 返回结构一一对应。 */
export interface LogTailResult {
  /** 本次读到的文本，可能以半行结尾。 */
  text: string;
  /** 下次轮询应传入的字节偏移；reset 为 true 时是 0。 */
  nextOffset: number;
  /** 读取时刻的文件字节大小。 */
  size: number;
  /** 本次读完后文件仍有剩余，可立即再拉一轮。 */
  truncated: boolean;
  /** 偏移已越过文件末尾（环形覆盖回卷），前端应清屏重读。 */
  reset: boolean;
}

/** 待渲染的一行：原文 + 预计算的级别。 */
export interface LogRow {
  /** 日志原文，不含换行符 */
  line: string;
  /** 识别出的级别，用于着色 */
  level: LogLevel;
}

/** JSON 行里的级别字段；只匹配 tracing 输出的 `"level":"INFO"` 形态。 */
const JSON_LEVEL_PATTERN = /"level"\s*:\s*"([A-Za-z]+)"/;

/** 普通文本行的级别词；按整词匹配，避免把消息里的单词当成级别。 */
const PLAIN_LEVEL_PATTERN = /\b(TRACE|DEBUG|INFO|WARN|ERROR)\b/;

/** 允许的级别集合：用于把 JSON 里的任意字符串收敛到 LogLevel。 */
const KNOWN_LEVELS: readonly LogLevel[] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];

/** 换行符：日志文件统一按 LF 切分，CRLF 在行尾单独剥掉。 */
const NEWLINE = "\n";

/** 回车符：Windows 文本可能以 CRLF 结尾，保留它会污染关键词匹配。 */
const CARRIAGE_RETURN = "\r";

/** 把任意字符串转成合法 LogLevel；未知值归 OTHER。 */
function normalizeLevel(raw: string): LogLevel {
  const upper = raw.toUpperCase();
  return KNOWN_LEVELS.find((level) => level === upper) ?? "OTHER";
}

/**
 * 识别一行日志的级别。
 *
 * 顺序：
 * 1. 先找 JSON 的 "level" 字段（tracing 默认格式）；
 * 2. 找不到再扫整行的级别词（Pretty 格式）；
 * 3. 都没有则归 OTHER。
 *
 * 对大小写不敏感：JSON 值正常是大写，但手工写入的日志可能是小写。
 */
export function lineLevel(line: string): LogLevel {
  const jsonMatch = JSON_LEVEL_PATTERN.exec(line);
  if (jsonMatch) {
    return normalizeLevel(jsonMatch[1]);
  }
  const plainMatch = PLAIN_LEVEL_PATTERN.exec(line.toUpperCase());
  return plainMatch ? normalizeLevel(plainMatch[1]) : "OTHER";
}

/**
 * 按关键词与级别过滤行。
 *
 * 关键词大小写不敏感，空关键词表示不按关键词过滤；
 * 级别为 ALL 时不按级别过滤。
 */
export function filterLines(
  lines: readonly string[],
  filter: { query: string; level: LevelFilter },
): string[] {
  const query = filter.query.trim().toLowerCase();
  return lines.filter((line) => {
    if (filter.level !== "ALL" && lineLevel(line) !== filter.level) {
      return false;
    }
    return query.length === 0 || line.toLowerCase().includes(query);
  });
}

/**
 * 裁剪缓冲区：超过上限时丢头保尾。
 *
 * 日志页只关心最新内容，保留尾部可以保证滚动位置与最新行一致；
 * max 小于等于 0 时返回空数组。
 */
export function trimToLimit(lines: readonly string[], max: number): string[] {
  if (max <= 0) return [];
  if (lines.length <= max) return lines.slice();
  return lines.slice(lines.length - max);
}

/**
 * 把增量文本切成完整行，半行留在 pending 里等下一块。
 *
 * 不能按字节偏移推行号：UTF-8 多字节字符与 CRLF 都可能跨块。
 * 这里只做「拼接 → 按 LF 切 → 最后一段回填 pending」。
 */
export function splitChunk(chunk: string, pending: string): { lines: string[]; pending: string } {
  const combined = pending + chunk;
  if (combined.length === 0) {
    return { lines: [], pending: "" };
  }
  const parts = combined.split(NEWLINE);
  // 最后一段没有换行符收尾，属于半行；为空串则说明恰好以换行结束。
  const tail = parts.pop() ?? "";
  const lines = parts.map((line) =>
    line.endsWith(CARRIAGE_RETURN) ? line.slice(0, -CARRIAGE_RETURN.length) : line,
  );
  return { lines, pending: tail };
}

/** 把字节数格式化成人类可读字符串（B / KiB / MiB），用于页脚。 */
export function formatBytes(bytes: number): string {
  /** 1 KiB 的字节数。 */
  const KIB = 1024;
  /** 1 MiB 的字节数。 */
  const MIB = KIB * 1024;
  if (bytes >= MIB) return `${(bytes / MIB).toFixed(1)} MiB`;
  if (bytes >= KIB) return `${(bytes / KIB).toFixed(1)} KiB`;
  return `${bytes} B`;
}

/** 一行日志的展示分段：JSON 行拆成时间 / 级别 / 正文，普通行退回原文。 */
export interface LogLineParts {
  /** 精简时间（MM-DD HH:MM:SS）；没有可识别时间戳时为空串 */
  time: string;
  /** 识别出的级别，用于着色 */
  level: LogLevel;
  /** 展示正文：JSON 行取 fields.message，缺失时退回整行原文 */
  message: string;
  /** 是否成功分段：false 时 time 为空、message 为整行原文 */
  structured: boolean;
}

/** 行首的 ISO 时间戳；只取到秒，毫秒与时区不参与显示。 */
const ISO_TIME_PREFIX = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?/;

/** 把 ISO 时间压成 `MM-DD HH:MM:SS`；无法识别时原样返回。 */
function shortenTime(raw: string): string {
  const matched = ISO_TIME_PREFIX.exec(raw);
  if (!matched) return raw;
  /* 下标从 1 开始：1=年 2=月 3=日 4=时 5=分 6=秒 */
  return `${matched[2]}-${matched[3]} ${matched[4]}:${matched[5]}:${matched[6]}`;
}

/** 从 tracing 的 fields 里取正文；message 之外的字段按 `key=value` 附在后面。 */
function fieldsMessage(fields: unknown): string {
  if (!fields || typeof fields !== "object") return "";
  const record = fields as Record<string, unknown>;
  const head = typeof record.message === "string" ? record.message : "";
  const extras = Object.entries(record)
    .filter(([key]) => key !== "message")
    .map(([key, value]) => `${key}=${typeof value === "string" ? value : JSON.stringify(value)}`);
  return head && extras.length > 0 ? `${head} ${extras.join(" ")}` : head;
}

/**
 * 把一行日志拆成可展示的三段。
 *
 * 优先按 tracing 的 JSON 行解析（时间 / 级别 / fields.message）；
 * 普通文本行只切行首 ISO 时间，正文保持原样；两者都失败时整行原文返回。
 * 纯函数，不依赖 DOM，供 LogStream 渲染与单测共用。
 */
export function parseLogLine(line: string): LogLineParts {
  const level = lineLevel(line);
  if (line.startsWith("{")) {
    try {
      const parsed = JSON.parse(line) as Record<string, unknown>;
      const message =
        fieldsMessage(parsed.fields) || (typeof parsed.message === "string" ? parsed.message : "");
      if (message) {
        const rawTime = typeof parsed.timestamp === "string" ? parsed.timestamp : "";
        return { time: shortenTime(rawTime), level, message, structured: true };
      }
    } catch {
      /* 不是合法 JSON：继续走普通文本分支 */
    }
  }
  const matched = ISO_TIME_PREFIX.exec(line);
  if (matched) {
    return {
      time: shortenTime(matched[0]),
      level,
      message: line.slice(matched[0].length).trim(),
      structured: true,
    };
  }
  return { time: "", level, message: line, structured: false };
}
