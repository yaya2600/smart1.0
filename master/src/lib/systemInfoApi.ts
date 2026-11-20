// 系统信息页的纯函数与类型层。
//
// 数据来自 Tauri 命令 `server_paths`（进程路径与存储）与 `server_profile`
// （生效中的 profile 摘要），服务端回执是 snake_case 的 JSON
// （`profile_path`、`database_size_bytes`、`amsi_etw` 等），页面内部统一转成 camelCase。
// 版本号不在这里重复造：界面版本由 `lib/version.ts` 的 `APP_DISPLAY_VERSION`
// 统一提供，避免同一个版本号在两处硬编码后走样。
//
// 本模块不碰 DOM、不碰 Tauri：回执容错是可单测的纯函数，
// 用 `node --experimental-strip-types --test` 直接跑。

import { tauriInvoke } from "./apiClient.ts";

/** 进程路径与存储快照；取不到的项统一为 null，页面显示占位符。 */
export interface SystemInfo {
  /** 启动时使用的 profile 路径（原样字符串，相对路径不做绝对化） */
  profilePath: string | null;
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
  profilePath: null,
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
    profilePath: asText(record.profile_path),
    databasePath: asText(record.database_path),
    databaseSizeBytes: asByteCount(record.database_size_bytes),
    lootDir: asText(record.loot_dir),
    logsDir: asText(record.logs_dir),
  };
}

/** 查询进程路径与存储快照；回执统一走 `parseSystemInfo`。 */
export async function systemInfo(): Promise<SystemInfo> {
  const raw = await tauriInvoke<unknown>("server_paths");
  return parseSystemInfo(raw);
}

/** 一个 AI 供应商的只读摘要：只有「连哪儿、能用哪些模型」，不含任何密钥字段。 */
export interface AiProviderSummary {
  /** 供应商稳定 ID，界面用它引用 */
  id: string;
  /** 显示名；profile 里留空时后端已回落成 ID */
  label: string;
  /** 协议类型：openai 或 anthropic；未知时为 null */
  kind: string | null;
  /** API 根地址；未配置时为 null */
  baseUrl: string | null;
  /** 可选模型清单，顺序即界面顺序 */
  models: string[];
  /** 未显式指定模型时的默认模型；未配置时为 null */
  defaultModel: string | null;
}

/** 生效中的 profile 摘要：把「这份 profile 到底设了什么」摊开给人看。 */
export interface ProfileSummary {
  /** profile 文件路径（启动期装配的原样字符串） */
  path: string | null;
  /** AMSI/ETW 默认档位；null 表示 profile 没写这一键 */
  amsiEtw: string | null;
  /** 默认休眠秒数；未配置时为 null */
  sleep: number | null;
  /** 默认抖动百分比；未配置时为 null */
  jitter: number | null;
  /** 64 位注入落点进程路径 */
  spawn64: string | null;
  /** 32 位注入落点进程路径 */
  spawn32: string | null;
  /** profile 是否含 `Ai` 段 */
  aiConfigured: boolean;
  /** 默认供应商 ID；未配置时为 null */
  aiDefaultProvider: string | null;
  /** 供应商清单；`Ai` 段缺失时为空数组 */
  aiProviders: AiProviderSummary[];
}

/** 全空摘要：首屏渲染前的占位，避免组件读到 undefined。 */
export const EMPTY_PROFILE_SUMMARY: ProfileSummary = {
  path: null,
  amsiEtw: null,
  sleep: null,
  jitter: null,
  spawn64: null,
  spawn32: null,
  aiConfigured: false,
  aiDefaultProvider: null,
  aiProviders: [],
};

/** 对象字段降级：非对象一律当成「没有这一段」，调用方不必层层判空。 */
function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** 非负整数解析；浮点、负数、字符串都返回 null。 */
function asCount(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

/** 字符串数组解析：丢弃非字符串项，整体不是数组时返回空数组。 */
function asTextList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

/** 单个供应商解析；缺 ID 的条目无法被界面引用，直接丢弃。 */
function parseAiProvider(input: unknown): AiProviderSummary | null {
  const record = asRecord(input);
  const id = asText(record?.id);
  if (record === null || id === null) return null;
  return {
    id,
    // 后端已把空 Label 回落成 ID；这里再兜一次，防止旧后端回执缺字段。
    label: asText(record.label) ?? id,
    kind: asText(record.kind),
    baseUrl: asText(record.base_url),
    models: asTextList(record.models),
    defaultModel: asText(record.default_model),
  };
}

/**
 * 解析 `server_profile` 回执。
 *
 * 与 `parseSystemInfo` 同一策略：字段缺失或类型不符就回落成 null / 空数组，
 * 宁可显示「未配置」，也不把「未知」说成「关闭」。`amsi_etw` 原样保留字符串，
 * 不做归一化——拼写错误必须能在界面上看见，而不是被悄悄当成 none。
 */
export function parseProfileSummary(input: unknown): ProfileSummary {
  const record = asRecord(input);
  if (record === null) {
    return { ...EMPTY_PROFILE_SUMMARY, aiProviders: [] };
  }
  const demon = asRecord(record.demon);
  const injection = asRecord(demon?.injection);
  const ai = asRecord(record.ai);
  const providers = Array.isArray(ai?.providers) ? ai.providers : [];
  return {
    path: asText(record.path),
    amsiEtw: asText(demon?.amsi_etw),
    sleep: asCount(demon?.sleep),
    jitter: asCount(demon?.jitter),
    spawn64: asText(injection?.spawn64),
    spawn32: asText(injection?.spawn32),
    aiConfigured: ai?.configured === true,
    aiDefaultProvider: asText(ai?.default_provider),
    aiProviders: providers
      .map(parseAiProvider)
      .filter((provider): provider is AiProviderSummary => provider !== null),
  };
}

/** 查询生效中的 profile 摘要；回执统一走 `parseProfileSummary`。 */
export async function profileSummary(): Promise<ProfileSummary> {
  const raw = await tauriInvoke<unknown>("server_profile");
  return parseProfileSummary(raw);
}

/**
 * 在系统文件管理器里打开 profile 所在目录。
 *
 * 不传路径参数：目录由后端按启动期装配的 `profile_path` 推导，
 * 前端无法指定任意路径。
 */
export async function revealProfile(): Promise<void> {
  await tauriInvoke<unknown>("server_reveal_profile");
}
