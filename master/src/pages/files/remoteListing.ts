//! 远端目录列表：下发 Demon 文件系统命令并解析文本表格。
//!
//! 为什么不复用 `sessionActions.ts`：那是旧 REST 轮询路径的一部分，v2 已删；
//! 这里只保留协议常量与解析器，事件订阅走注入的 `TransferEventSource`。

import {
  TRANSFER_TIMEOUT_MS,
  TransferTimeoutError,
  extractEventEntries,
  type AwaitTransferOptions,
  type TransferEventSource,
} from "../../lib/fileTransfer.ts";
import type { RemoteEntry, RemoteListing } from "./types.ts";

/** DemonCommand::CommandFs 的十进制字符串形式（0x0F）。 */
const COMMAND_FS_ID = "15";

/**
 * 目录查询参数：`path;explorer;subdirs;files_only;dirs_only;starts;contains;ends`。
 * 后三项留空表示不过滤文件名；四个布尔全为 false 表示列出目录并返回完整信息。
 */
const FS_DIR_FLAGS = "false;false;false;false;;;";

/** 修改时间列宽度（字符数）：`MM/DD/YYYY HH:mm` 共 16 字符，留 1 位分隔。 */
const DIR_MODIFIED_WIDTH = 17;

/** 类型列起始位置（从 0 计）。 */
const DIR_TYPE_START = 21;

/** 类型列宽度：`<DIR>` / `<JUNCTION>` / `<SYMLINK>` 取前 5 字符判目录。 */
const DIR_TYPE_WIDTH = 5;

/** 大小列起始位置。 */
const DIR_SIZE_START = 28;

/** 大小列宽度。 */
const DIR_SIZE_WIDTH = 12;

/** 名称列起始位置。 */
const DIR_NAME_START = 43;

/** 等待目录结果期间的单次休眠切片，单位毫秒。 */
const LIST_WAIT_SLICE_MS = 50;

/** 完成标记：`Directory of ...` 存在时，文本出现文件/目录计数行即认为输出结束。 */
const LIST_DONE_PATTERN = /^\s*\d+\s+(File\(s\)|Folders?\(s\))/m;

/** core 对目录查询的显式完成文案；fs dir 不产生 EXIT，靠它收口。 */
const LIST_DONE_MESSAGES = ["Directory listing completed", "No file or folder was found"] as const;

/** agent id 在协议里必须大写；会话列表里保存的是小写。 */
function demonId(agentId: string): string {
  return agentId.toUpperCase();
}

/**
 * 构造目录查询任务。
 *
 * 路径里的分号是协议字段分隔符，无法转义，因此直接拒绝而不是发出错误命令。
 */
export function buildFileListTask(agentId: string, path: string) {
  const target = path.trim() || ".";
  if (target.includes(";")) {
    throw new Error("路径包含分号，文件系统协议无法编码该路径");
  }
  return {
    TaskID: "",
    CommandID: COMMAND_FS_ID,
    CommandLine: `ls ${target}`,
    Command: "fs",
    SubCommand: "dir",
    Arguments: `${target};${FS_DIR_FLAGS}`,
    DemonID: demonId(agentId),
  };
}

/** 解析一行目录表格；不是数据行（表头/分隔线/统计行）时返回 null。 */
function parseDirectoryLine(line: string): RemoteEntry | null {
  const modified = line.slice(0, DIR_MODIFIED_WIDTH).trim();
  // 修改时间是最可靠的行首特征：不匹配就说明不是数据行。
  if (!/^\d{2}\/\d{2}\/\d{4}\s+\d{2}:\d{2}$/.test(modified)) return null;
  const typeText = line.slice(DIR_TYPE_START, DIR_TYPE_START + DIR_TYPE_WIDTH).trim();
  const size = line.slice(DIR_SIZE_START, DIR_SIZE_START + DIR_SIZE_WIDTH).trim();
  const name = line.slice(DIR_NAME_START).trim();
  if (!name) return null;
  return { name, isDir: typeText === "<DIR>", size, modified };
}

/** 把 agent 返回的整段文本解析成目录列表。 */
export function parseDirectoryTable(text: string): RemoteListing {
  const lines = text.split(/\r?\n/);
  let path: string | null = null;
  const entries: RemoteEntry[] = [];
  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (trimmed.startsWith("Directory of ")) {
      path = trimmed.slice("Directory of ".length).trim();
      continue;
    }
    if (/^\d+\s+File\(s\)/.test(trimmed)) continue;
    if (/^\d+\s+Folders?\(s\)/.test(trimmed)) continue;
    if (trimmed === "No file or folder was found") continue;
    const entry = parseDirectoryLine(line);
    if (entry) entries.push(entry);
  }
  return { path, entries };
}

/** 拼接远端路径：沿用目录本身的分隔符风格，避免 Windows 下混用斜杠。 */
export function joinRemotePath(base: string, name: string): string {
  const trimmed = base.trim() || ".";
  const separator = trimmed.includes("\\") || /^[A-Za-z]:/.test(trimmed) ? "\\" : "/";
  if (trimmed.endsWith("\\") || trimmed.endsWith("/")) return `${trimmed}${name}`;
  return `${trimmed}${separator}${name}`;
}

/** 取远端路径的上一级；已到根时返回根本身，路径未就绪时返回原值。 */
export function parentRemotePath(path: string): string {
  const trimmed = path.trim();
  if (!trimmed || trimmed === "." || trimmed === "..") return trimmed || ".";
  if (/^[\\/]+$/.test(trimmed)) return trimmed.startsWith("/") ? "/" : "\\";
  const normalized = trimmed.replace(/[\\/]+$/, "");
  if (/^[A-Za-z]:$/.test(normalized)) return `${normalized}\\`;
  if (normalized === "/") return "/";
  const slashIndex = Math.max(normalized.lastIndexOf("\\"), normalized.lastIndexOf("/"));
  if (slashIndex < 0) return normalized;
  if (slashIndex === 0) return "/";
  const parent = normalized.slice(0, slashIndex);
  if (/^[A-Za-z]:$/.test(parent)) return `${parent}\\`;
  return parent || "/";
}

/** 默认休眠实现：把 setTimeout 包成 Promise。 */
function defaultSleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * 订阅事件流，直到本次目录任务输出结束或超时。
 *
 * 完成判定：出现 `EXIT` 类回执，或累计文本已包含文件/目录统计行。
 * 不使用 REST 轮询；超时抛 `TransferTimeoutError`，界面据此提示 agent 未响应。
 */
export async function awaitFileListWith(
  source: TransferEventSource,
  taskId: string,
  timeoutMs: number = TRANSFER_TIMEOUT_MS,
  options: AwaitTransferOptions = {},
): Promise<RemoteListing> {
  const now = options.now ?? Date.now;
  const sleep = options.sleep ?? defaultSleep;
  const deadline = now() + timeoutMs;

  const chunks: string[] = [];
  let finished = false;
  /** 事件里出现的错误；抛到等待循环才能被调用方捕获。 */
  let failure: Error | null = null;

  /** 事件回调：只认本次任务，命中完成标记后停止收集。 */
  const handle = (payload: unknown): void => {
    if (finished) return;
    for (const entry of extractEventEntries(payload)) {
      if ((entry.task_id ?? "") !== taskId) continue;
      const type = (entry.response_type ?? "").toUpperCase();
      const text = [entry.message ?? "", entry.output ?? ""]
        .map((part) => part.trim())
        .filter(Boolean)
        .join("\n");
      if (text) chunks.push(text);
      if (type.includes("ERROR")) {
        failure = new Error(text || "agent 返回目录查询错误");
        finished = true;
        return;
      }
      const joined = chunks.join("\n");
      if (
        type.includes("EXIT") ||
        LIST_DONE_PATTERN.test(joined) ||
        LIST_DONE_MESSAGES.some((marker) => (entry.message ?? "").includes(marker))
      ) {
        finished = true;
        return;
      }
    }
  };

  const subscribed = source.subscribe(handle);
  let unsubscribe: (() => void) | null = null;
  try {
    unsubscribe = typeof subscribed === "function" ? subscribed : await subscribed;
    while (!finished) {
      if (now() >= deadline) throw new TransferTimeoutError(timeoutMs);
      await sleep(LIST_WAIT_SLICE_MS);
    }
  } finally {
    unsubscribe?.();
  }

  if (failure !== null) throw failure;
  return parseDirectoryTable(chunks.join("\n"));
}
