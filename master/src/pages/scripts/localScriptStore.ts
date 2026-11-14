// 脚本库的本机文件存储层。
//
// 数据源：Rust 侧 local_fs_list / local_fs_read / local_fs_write / local_fs_stat。
// 存储模型：每次保存写一份带毫秒时间戳的索引快照，读取时取时间最新的一份。
// 为什么用快照而不是原地覆盖：底层写文件接口对同名文件会改名，原地覆盖无法保证
// 下次列目录时还能找到「同一个」文件；快照天然按时间排序，旧文件残留也不会影响结果。
//
// localStorage 仍保留一份镜像：useNavCounts 与页面徽章依赖 loadScripts() 同步取值，
// 且镜像让页面在文件层暂时不可用时仍能展示上次成功的数据。

import {
  localFsList,
  localFsRead,
  localFsStat,
  localFsWrite,
} from "../../lib/commands";
import { parseScripts, saveScripts, type ScriptRecord } from "../../lib/scriptLibrary";
import {
  buildSnapshotFileName,
  decodeBase64Utf8,
  encodeBase64Utf8,
  isSnapshotFileName,
  parseSnapshotTimestamp,
} from "./scriptCodec";

/** local_fs_list 返回的目录项；字段与 Rust serde camelCase 对齐。 */
export interface LocalFsEntry {
  /** 文件名（不含目录） */
  name: string;
  /** 绝对路径 */
  path: string;
  /** 是否目录 */
  isDir: boolean;
  /** 文件大小，单位字节 */
  size: number;
  /** 最近修改时刻，单位毫秒；底层读不到时为 null */
  modifiedMs: number | null;
}

/** local_fs_list 返回的目录清单。 */
export interface LocalFsListing {
  /** 当前目录绝对路径 */
  path: string;
  /** 上级目录绝对路径；根目录为 null */
  parent: string | null;
  /** 目录项列表 */
  entries: LocalFsEntry[];
}

/** local_fs_read 返回的文件载荷。 */
export interface LocalFsPayload {
  /** 文件名 */
  name: string;
  /** 文件大小，单位字节 */
  size: number;
  /** base64 内容 */
  content: string;
}

/** local_fs_stat 返回的元信息。 */
export interface LocalFsStat {
  /** 文件名 */
  name: string;
  /** 绝对路径 */
  path: string;
  /** 文件大小，单位字节 */
  size: number;
}

/** 平台目录分隔符判定用：Windows 绝对路径含反斜杠。 */
const WINDOWS_SEPARATOR = "\\";

/** 非 Windows 平台的目录分隔符。 */
const POSIX_SEPARATOR = "/";

/**
 * 把目录与文件名拼成绝对路径。
 *
 * @param directory 目录绝对路径（来自 local_fs_list）
 * @param fileName 文件名
 * @returns 使用平台分隔符的绝对路径
 */
export function joinDirectoryPath(directory: string, fileName: string): string {
  const separator = directory.includes(WINDOWS_SEPARATOR) ? WINDOWS_SEPARATOR : POSIX_SEPARATOR;
  return directory.endsWith(separator) ? `${directory}${fileName}` : `${directory}${separator}${fileName}`;
}

/** 取出最新的快照目录项；没有快照时返回 null。 */
function latestSnapshot(entries: LocalFsEntry[]): LocalFsEntry | null {
  let best: LocalFsEntry | null = null;
  let bestStamp = -1;
  for (const entry of entries) {
    if (entry.isDir || !isSnapshotFileName(entry.name)) continue;
    // 文件名时间戳优先；文件名不带时间戳时退回文件系统修改时间
    // 文件名时间戳优先；文件名不带时间戳时退回文件系统修改时间，
    // 两者都取不到就记成 -1，保证任何条目都能参与「取最大」的比较。
    const stamp = parseSnapshotTimestamp(entry.name) ?? entry.modifiedMs ?? -1;
    if (stamp > bestStamp) {
      bestStamp = stamp;
      best = entry;
    }
  }
  return best;
}

/** 把镜像写入 localStorage 并广播变更，保证侧栏徽章即时更新。 */
function mirrorToLocalStorage(records: ScriptRecord[]): void {
  // saveScripts 内部已做异常吞掉与事件广播，这里不需要再判返回值
  saveScripts(records);
}

/**
 * 从本机目录读取脚本库。
 *
 * @returns 合法脚本数组；目录里没有快照时返回空数组
 * @throws 目录或文件读取失败时抛出中文错误，页面负责展示
 */
export async function loadScriptLibrary(): Promise<ScriptRecord[]> {
  let listing: LocalFsListing;
  try {
    listing = await localFsList<LocalFsListing>();
  } catch (error) {
    throw new Error(`读取本机脚本目录失败：${describeError(error)}`);
  }
  const snapshot = latestSnapshot(listing.entries ?? []);
  if (snapshot === null) return [];
  let payload: LocalFsPayload;
  try {
    payload = await localFsRead<LocalFsPayload>(snapshot.path);
  } catch (error) {
    throw new Error(`读取脚本快照失败：${describeError(error)}`);
  }
  const records = parseScripts(decodeBase64Utf8(payload.content));
  // 文件是权威来源；顺手刷新镜像，侧栏徽章与其它页面立刻对齐
  mirrorToLocalStorage(records);
  return records;
}

/**
 * 把脚本库写成一份新的本机快照。
 *
 * @param records 完整脚本数组（调用方已合并增删改）
 * @param now 快照时刻，默认系统时间；测试可注入固定值
 * @throws 写入或校验失败时抛出中文错误
 */
export async function saveScriptLibrary(
  records: ScriptRecord[],
  now: Date = new Date(),
): Promise<void> {
  let listing: LocalFsListing;
  try {
    listing = await localFsList<LocalFsListing>();
  } catch (error) {
    throw new Error(`打开本机脚本目录失败：${describeError(error)}`);
  }
  // 同一毫秒内连续保存会撞名；文件名只用于排序，撞名时后一次覆盖前一次也符合预期
  const fileName = buildSnapshotFileName(now.getTime());
  const filePath = joinDirectoryPath(listing.path, fileName);
  const base64 = encodeBase64Utf8(JSON.stringify(records));
  try {
    await localFsWrite<unknown>(filePath, base64);
  } catch (error) {
    throw new Error(`写入脚本快照失败：${describeError(error)}`);
  }
  try {
    // 写完立刻 stat：确认落盘成功，避免界面显示“已保存”但文件其实没写进去
    await localFsStat<LocalFsStat>(filePath);
  } catch (error) {
    throw new Error(`脚本快照写入后校验失败：${describeError(error)}`);
  }
  mirrorToLocalStorage(records);
}

/** 把任意抛出值收敛成一句可读文本。 */
function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}