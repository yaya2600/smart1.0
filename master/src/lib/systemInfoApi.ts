// 系统信息页的纯函数与类型层。
//
// 数据来自 Tauri 命令 `server_paths`（进程路径与存储），服务端回执是
// snake_case 的 JSON（`database_path`、`database_size_bytes` 等），
// 页面内部统一转成 camelCase。版本号不在这里重复造：界面版本由
// `lib/version.ts` 的 `APP_DISPLAY_VERSION` 统一提供，避免同一个版本号
// 在两处硬编码后走样。
//
// 本模块不碰 DOM、不碰 Tauri：回执容错是可单测的纯函数，
// 用 `node --experimental-strip-types --test` 直接跑。

import { tauriInvoke } from "./apiClient.ts";

/** 进程路径与存储快照；取不到的项统一为 null，页面显示占位符。 */
export interface SystemInfo {
  /** 启动时解析出的 SQLite 文件路径 */
  databasePath: string | null;
  /** 数据库文件字节数；文件尚未落盘或不可读时为 null（不谎报 0） */
  databaseSizeBytes: number | null;
  /** 下载产物目录（数据库同卷的 `loot/`） */
  lootDir: string | null;
  /** 服务端日志目录（exe 同级 `logs/`）；推导失败时为 null */
  logsDir: string | null;
}

/** 全空快照：首屏渲染前的占位，避免组件读到 undefined。 */
export const EMPTY_SYSTEM_INFO: SystemInfo = {
  databasePath: null,
  databaseSizeBytes: null,
  lootDir: null,
  logsDir: null,
};

/** 非负整数解析：浮点、负数、非数字与字符串都返回 null。 */
function asByteCount(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
    return null;
  }
  return value;
}

/** 字符串字段解析：非字符串或空白串返回 null，供调用方兜底。 */
function asText(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

/**
 * 去掉 Windows verbatim 前缀。
 *
 * 服务端路径由 `std::fs::canonicalize` 一类调用产出，Windows 上会带
 * `\\?\` 长路径前缀（UNC 则是 `\\?\UNC\server\share`）。这是命令行层
 * 的写法，直接摆到界面上既难读又像乱码；展示前统一还原成普通路径。
 * 非 Windows 或本来就没有前缀的路径原样返回。
 */
export function stripVerbatimPrefix(value: string | null): string | null {
  if (value === null) return null;
  if (value.startsWith("\\\\?\\UNC\\")) return `\\\\${value.slice(8)}`;
  if (value.startsWith("\\\\?\\")) return value.slice(4);
  return value;
}

/**
 * 解析 `server_paths` 回执。
 *
 * 任何字段缺失、类型不符或取不到值都回落成 null：系统信息页宁可显示
 * 占位符，也不把「未知」伪装成 0 字节或空字符串。回执结构完全不可用时
 * 返回全空快照，绝不抛异常中断渲染。
 */
export function parseSystemInfo(input: unknown): SystemInfo {
  if (input === null || typeof input !== "object") {
    return { ...EMPTY_SYSTEM_INFO };
  }
  const record = input as Record<string, unknown>;
  return {
    databasePath: stripVerbatimPrefix(asText(record.database_path)),
    databaseSizeBytes: asByteCount(record.database_size_bytes),
    lootDir: stripVerbatimPrefix(asText(record.loot_dir)),
    logsDir: stripVerbatimPrefix(asText(record.logs_dir)),
  };
}

/** 查询进程路径与存储快照；回执统一走 `parseSystemInfo`。 */
export async function systemInfo(): Promise<SystemInfo> {
  const raw = await tauriInvoke<unknown>("server_paths");
  return parseSystemInfo(raw);
}
