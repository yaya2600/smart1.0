// AI 供应商设置的数据层：Tauri 命令 `ai_settings_get` / `ai_settings_set` 的
// 类型定义、回执容错与调用封装。
//
// 后端命令见 `master/src-tauri/src/commands/ai_settings.rs`，回执一律 camelCase。
// 本模块不碰 DOM：`parseAiSettings` 是可单测的纯函数，字段缺失或类型不符时
// 回落到默认值，绝不抛异常打断设置页渲染。
//
// 安全口径（必须与后端一致）：API 密钥按用户要求**明文**写进本地 SQLite，
// 界面只展示末四位。本模块只负责搬运，不做任何加密或脱敏计算。

import { tauriInvoke } from "./apiClient.ts";

/** 供应商协议类型；与后端 `KINDS` 常量一一对应。 */
export type AiProviderKind = "openai" | "anthropic";

/** 上下文预算档位；与后端 `BUDGET_TIERS` 及 `ai-core` 的 `BudgetTier` 一致。 */
export type AiBudgetTier = "standard" | "extended" | "deep";

/** AI 预算四项；字段与后端 `budget_to_json` 一致。 */
export interface AiBudgetSettings {
  /** 默认档位：决定单次请求可用的上下文窗口（128k / 400k / 1M） */
  contextTier: AiBudgetTier;
  /** 上下文窗口硬上限（token）；实际还会被档位与模型窗口取最小值 */
  maxContextTokens: number;
  /** 单次 run 累计 token 上限；超限立即停止 */
  maxRunTokens: number;
  /** 单次 run 费用上限（美元）；null=不限 */
  maxRunCostUsd: number | null;
}

/** 预算兜底值；与后端 `AiBudgetConfig::default()` 保持一致。 */
export const DEFAULT_AI_BUDGET: AiBudgetSettings = {
  contextTier: "standard",
  maxContextTokens: 1_000_000,
  maxRunTokens: 200_000,
  maxRunCostUsd: null,
};

/** 一条供应商的非秘密配置；字段与后端 `provider_to_json` 一致。 */
export interface AiProviderSettings {
  /** 供应商唯一标识，落库后作为密钥条目的后缀 */
  id: string;
  /** 界面展示名 */
  label: string;
  /** 协议类型：openai 兼容 / anthropic 原生 */
  kind: AiProviderKind;
  /** 接口基址，例如 `https://api.deepseek.com/v1` */
  baseUrl: string;
  /** 可选模型列表，至少一项 */
  models: string[];
  /** 默认模型，必须落在 models 里（后端会把不存在的值回落到第一项） */
  defaultModel: string;
  /** 单次回复 token 上限 */
  maxTokens: number;
  /** 上下文窗口 token 数；null=未配置，走供应商默认 */
  contextWindowTokens: number | null;
  /** 为输出预留的 token 数；null=未配置 */
  outputReserveTokens: number | null;
  /** 输入价格（每百万 token）；null=未配置，不参与预估 */
  inputPricePerMillion: number | null;
  /** 输出价格（每百万 token）；null=未配置 */
  outputPricePerMillion: number | null;
  /** 命中缓存的输入价格（每百万 token）；null=未配置 */
  cachedInputPricePerMillion: number | null;
  /** 是否支持视觉图片输入；null=跟随协议默认（OpenAI 默认关、Anthropic 默认开） */
  vision: boolean | null;
  /** 密钥环境变量名；只读透传，保存时必须原样回传 */
  apiKeyEnv: string;
  /** 密钥文件路径；只读透传，保存时必须原样回传 */
  apiKeyFile: string;
}

/** 某个供应商的密钥状态：只有“有没有”和末四位，不含完整 key。 */
export interface SecretStatus {
  /** true=数据库里已有这条密钥 */
  hasKey: boolean;
  /** 密钥末四位（不足四位时为整串）；没有密钥时为 null */
  tail4: string | null;
}

/** 设置页一次读取的完整快照。 */
export interface AiSettingsSnapshot {
  /** 当前供应商列表 */
  providers: AiProviderSettings[];
  /** 默认供应商 ID；空串表示还没配置 */
  defaultProvider: string;
  /** 以供应商 ID 为键的密钥状态表 */
  secretStatus: Record<string, SecretStatus>;
  /** AI 预算四项 */
  budget: AiBudgetSettings;
}

/** 首屏占位：没有任何配置时渲染成空列表，而不是 undefined 崩溃。 */
export const EMPTY_AI_SETTINGS: AiSettingsSnapshot = {
  providers: [],
  defaultProvider: "",
  secretStatus: {},
  budget: { ...DEFAULT_AI_BUDGET },
};

/** 保存时提交的单条供应商：非秘密配置 + 本次输入的新密钥。 */
export interface AiProviderSaveInput extends AiProviderSettings {
  /** 新密钥；空串表示“保持库里的原值不动” */
  key: string;
}

/** `ai_settings_set` 的完整入参。 */
export interface AiSettingsSavePayload {
  /** 保存后的完整供应商列表 */
  providers: AiProviderSaveInput[];
  /** 默认供应商 ID；不在列表里时后端回落到第一项 */
  defaultProvider: string;
  /** 需要一并清理密钥的旧供应商 ID */
  removedIds: string[];
  /** AI 预算四项；整块提交，缺项由后端沿用当前值 */
  budget: AiBudgetSettings;
}

/** `ai_settings_set` 的回执。 */
export interface AiSettingsSaveResult {
  /** 后端已支持热重载时为 false；仅旧版或异常降级时为 true */
  restartRequired: boolean;
  /** 后端实际生效的默认供应商 ID */
  defaultProvider: string;
}

/** 非空字符串；类型不符或空白串返回空串。 */
function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** 可空布尔值：只接受显式 boolean，其余一律 null（跟随协议默认）。 */
function nullableBool(value: unknown): boolean | null {
  return typeof value === "boolean" ? value : null;
}

/** 可空数字：只接受有限数值，其余一律 null。 */
function nullableNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

/** 正整数：非整数、0、负数与类型不符都回落到兜底值。 */
function positiveInt(value: unknown, fallback: number): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value <= 0) {
    return fallback;
  }
  return value;
}

/** 协议类型：只认 openai / anthropic，其它值按 openai 处理。 */
function kind(value: unknown): AiProviderKind {
  return value === "anthropic" ? "anthropic" : "openai";
}

/** 模型列表：去空白、去空项、去重，保持输入顺序。 */
function modelList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (trimmed === "" || out.includes(trimmed)) continue;
    out.push(trimmed);
  }
  return out;
}

/** 解析单个供应商；结构完全不可用时返回 null，由调用方跳过。 */
function parseProvider(input: unknown): AiProviderSettings | null {
  if (input === null || typeof input !== "object") return null;
  const record = input as Record<string, unknown>;
  const id = text(record.id).trim();
  if (id === "") return null;

  const models = modelList(record.models);
  const defaultModel = text(record.defaultModel).trim();

  return {
    id,
    label: text(record.label).trim() || id,
    kind: kind(record.kind),
    baseUrl: text(record.baseUrl),
    models,
    defaultModel: models.includes(defaultModel) ? defaultModel : (models[0] ?? ""),
    maxTokens: positiveInt(record.maxTokens, 8192),
    contextWindowTokens: nullableNumber(record.contextWindowTokens),
    outputReserveTokens: nullableNumber(record.outputReserveTokens),
    inputPricePerMillion: nullableNumber(record.inputPricePerMillion),
    outputPricePerMillion: nullableNumber(record.outputPricePerMillion),
    cachedInputPricePerMillion: nullableNumber(record.cachedInputPricePerMillion),
    vision: nullableBool(record.vision),
    apiKeyEnv: text(record.apiKeyEnv),
    apiKeyFile: text(record.apiKeyFile),
  };
}

/** 解析密钥状态表；未知结构按“没有密钥”处理。 */
function parseSecretStatus(input: unknown): Record<string, SecretStatus> {
  const out: Record<string, SecretStatus> = {};
  if (input === null || typeof input !== "object") return out;
  for (const [id, raw] of Object.entries(input as Record<string, unknown>)) {
    const record = raw !== null && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
    out[id] = {
      hasKey: record.hasKey === true,
      tail4: typeof record.tail4 === "string" ? record.tail4 : null,
    };
  }
  return out;
}

/** 档位：只认三个合法值，其余回落 standard。 */
function budgetTier(value: unknown): AiBudgetTier {
  return value === "extended" || value === "deep" ? value : "standard";
}

/** 解析预算四项；类型不符时逐项回落默认值。 */
export function parseBudget(input: unknown): AiBudgetSettings {
  const record = input !== null && typeof input === "object" ? (input as Record<string, unknown>) : {};
  const cost = nullableNumber(record.maxRunCostUsd);
  return {
    contextTier: budgetTier(record.contextTier),
    maxContextTokens: positiveInt(record.maxContextTokens, DEFAULT_AI_BUDGET.maxContextTokens),
    maxRunTokens: positiveInt(record.maxRunTokens, DEFAULT_AI_BUDGET.maxRunTokens),
    // 负数在界面上没有意义，读回时直接当“不限”，避免展示一个永远触发的闸门。
    maxRunCostUsd: cost !== null && cost >= 0 ? cost : null,
  };
}

/**
 * 解析 `ai_settings_get` 回执。
 *
 * 任一字段缺失或类型不符都回落默认值：设置页宁可显示空列表，也不因一条
 * 脏数据整页崩掉。结构完全不可用时返回全空快照。
 */
export function parseAiSettings(input: unknown): AiSettingsSnapshot {
  if (input === null || typeof input !== "object") {
    return { ...EMPTY_AI_SETTINGS, providers: [], secretStatus: {}, budget: { ...DEFAULT_AI_BUDGET } };
  }
  const record = input as Record<string, unknown>;
  const providers = Array.isArray(record.providers)
    ? record.providers.map(parseProvider).filter((item): item is AiProviderSettings => item !== null)
    : [];

  const requestedDefault = text(record.defaultProvider).trim();
  const defaultProvider = providers.some((item) => item.id === requestedDefault)
    ? requestedDefault
    : (providers[0]?.id ?? "");

  return {
    providers,
    defaultProvider,
    secretStatus: parseSecretStatus(record.secretStatus),
    budget: parseBudget(record.budget),
  };
}

/** 读取当前设置；首次打开时后端会回落到供应商设置里的生效配置。 */
export async function aiSettingsGet(): Promise<AiSettingsSnapshot> {
  const raw = await tauriInvoke<unknown>("ai_settings_get");
  return parseAiSettings(raw);
}

/**
 * 保存设置。
 *
 * 注意 invoke 的实参形态：后端形参名是 `payload`，必须包一层
 * `{ payload }`，直接展开对象会报“缺少 payload”。
 */
export async function aiSettingsSet(payload: AiSettingsSavePayload): Promise<AiSettingsSaveResult> {
  const raw = await tauriInvoke<unknown>("ai_settings_set", { payload });
  const record = raw !== null && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  return {
    restartRequired: record.restartRequired !== false,
    defaultProvider: text(record.defaultProvider),
  };
}
