//! 条目视图访问器：把本地 / Agent 远端 / SFTP 远端条目映射成统一排序值与展示文本。
//!
//! 为什么集中在这里：两端文件页对「目录大小显示占位符、文件大小走 formatBytes、
//! Agent 远端大小/时间要解析文本表」的口径必须完全一致，放在纯函数模块里便于单测。

import { formatBytes } from "../../../lib/payloadFormat.ts";
import type { SftpEntry } from "../../../lib/sftpApi.ts";
import { parseRemoteModifiedMs, parseRemoteSize } from "../agentFsOps.ts";
import { formatLocalTime } from "../format.ts";
import { joinRemotePath } from "../remoteListing.ts";
import type { LocalEntry, RemoteEntry } from "../types.ts";
import type { EntryView } from "./types.ts";

/** 目录大小占位符。 */
const DIR_SIZE_PLACEHOLDER = "—";

/** 缺失修改时间占位符。 */
const EMPTY_TIME_PLACEHOLDER = "—";

/** 解析不到大小且 agent 也没给文本时的回落文案。 */
const ZERO_SIZE_TEXT = "0 B";

/** 格式化远端修改时间为紧凑 `MM-DD HH:mm`；缺失或非正值显示占位符。 */
export function formatShortTime(unixMs: number | null | undefined): string {
  if (!unixMs || unixMs <= 0) return EMPTY_TIME_PLACEHOLDER;
  return formatLocalTime(unixMs);
}

/** 本地条目视图访问器（Agent FS 与 SFTP 两端共用）。 */
export const LOCAL_ENTRY_VIEW: EntryView<LocalEntry> = {
  key: (entry) => entry.path,
  path: (entry) => entry.path,
  size: (entry) => entry.size,
  sizeText: (entry) => (entry.isDir ? DIR_SIZE_PLACEHOLDER : formatBytes(entry.size)),
  modified: (entry) => entry.modifiedMs ?? 0,
  modifiedText: (entry) => formatLocalTime(entry.modifiedMs),
};

/** 构造 Agent 远端条目视图访问器（路径依赖当前远端目录）。 */
export function createAgentRemoteView(remoteDir: string): EntryView<RemoteEntry> {
  return {
    key: (entry) => entry.name,
    path: (entry) => (remoteDir ? joinRemotePath(remoteDir, entry.name) : entry.name),
    size: (entry) => parseRemoteSize(entry.size),
    sizeText: (entry) => {
      if (entry.isDir) return DIR_SIZE_PLACEHOLDER;
      const parsed = parseRemoteSize(entry.size);
      return parsed > 0 ? formatBytes(parsed) : entry.size || ZERO_SIZE_TEXT;
    },
    modified: (entry) => parseRemoteModifiedMs(entry.modified),
    modifiedText: (entry) => entry.modified || EMPTY_TIME_PLACEHOLDER,
  };
}

/** SFTP 远端条目视图访问器（条目自带绝对路径与毫秒时间戳）。 */
export const SFTP_ENTRY_VIEW: EntryView<SftpEntry> = {
  key: (entry) => entry.path,
  path: (entry) => entry.path,
  size: (entry) => entry.size,
  sizeText: (entry) => (entry.isDir ? DIR_SIZE_PLACEHOLDER : formatBytes(entry.size)),
  modified: (entry) => entry.modifiedUnixMs,
  modifiedText: (entry) => formatShortTime(entry.modifiedUnixMs),
};
