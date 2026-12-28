// AI 供应商设置页的草稿层：快照 → 可编辑草稿、草稿 → 保存入参。
//
// 为什么要中间这层：快照里的数字是可空 number、模型是数组，直接塞进受控
// 输入框会变成 `undefined` / `[object Array]`；草稿把两者都转成字符串，
// 用户输入过程中不会被后端回执改写。所有函数都是纯函数，便于单测。
//
// 安全口径：密钥输入框里只保存“本次要写入的新 key”，保存成功后一律清空；
// 已存在的密钥永远不回到界面，只显示后端的末四位。

import type {
  AiBudgetSettings,
  AiProviderKind,
  AiProviderSaveInput,
  AiProviderSettings,
  AiSettingsSavePayload,
  AiSettingsSnapshot,
} from "../../lib/aiSettingsApi.ts";

/** 供应商视觉能力三态：跟随协议默认 / 强制开启 / 强制关闭。 */
export type VisionMode = "auto" | "on" | "off";

/** 单条供应商的编辑草稿；数字字段与模型列表都以字符串形态保存。 */
export interface ProviderDraft {
  /** 唯一标识；新建行可编辑，已落库的行锁定 */
  id: string;
  /** 界面展示名 */
  label: string;
  /** 协议类型 */
  kind: AiProviderKind;
  /** 接口基址 */
  baseUrl: string;
  /** 模型列表，一行一个或用逗号分隔 */
  modelsText: string;
  /** 默认模型 */
  defaultModel: string;
  /** 视觉图片输入覆写：auto=跟随协议默认，on=开启，off=关闭 */
  vision: VisionMode;
  /** 单次回复 token 上限 */
  maxTokens: string;
  /** 上下文窗口 token 数；空串=未配置 */
  contextWindowTokens: string;
  /** 输出预留 token 数；空串=未配置 */
  outputReserveTokens: string;
  /** 输入价格（每百万 token）；空串=未配置 */
  inputPricePerMillion: string;
  /** 输出价格（每百万 token）；空串=未配置 */
  outputPricePerMillion: string;
  /** 命中缓存的输入价格（每百万 token）；空串=未配置 */
  cachedInputPricePerMillion: string;
  /** 密钥环境变量名；只读透传，界面不编辑但必须原样回传 */
  apiKeyEnv: string;
  /** 密钥文件路径；只读透传，同上 */
  apiKeyFile: string;
  /** 本次输入的新密钥；空串=保持库里原值 */
  key: string;
  /** 是否为本次新增的行（决定 ID 是否可编辑） */
  isNew: boolean;
  /** 落库时的原始 ID；删除时用它记入 removedIds */
  originalId: string;
}

/** 单次回复 token 上限的兜底值；与后端 `DEFAULT_MAX_TOKENS` 一致。 */
const DEFAULT_MAX_TOKENS = "8192";

/** 删除后仍需清理密钥的旧 ID 列表里，去重用的分隔符说明：直接 Set。 */
export function uniqueIds(ids: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const id of ids) {
    const trimmed = id.trim();
    if (trimmed === "" || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

/** 可空数字 → 输入框文本；null / 缺失都渲染成空串。 */
function numberText(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value) ? String(value) : "";
}

/** 后端可空视觉布尔值 → 表单三态。 */
export function toVisionMode(value: boolean | null | undefined): VisionMode {
  if (value === true) return "on";
  if (value === false) return "off";
  return "auto";
}

/** 表单三态 → 后端可空视觉布尔值。 */
export function fromVisionMode(mode: VisionMode): boolean | null {
  if (mode === "on") return true;
  if (mode === "off") return false;
  return null;
}

/** 快照里的一条供应商 → 草稿。 */
function toDraft(provider: AiProviderSettings): ProviderDraft {
  return {
    id: provider.id,
    label: provider.label,
    kind: provider.kind,
    baseUrl: provider.baseUrl,
    modelsText: provider.models.join("\n"),
    defaultModel: provider.defaultModel,
    vision: toVisionMode(provider.vision),
    maxTokens: numberText(provider.maxTokens),
    contextWindowTokens: numberText(provider.contextWindowTokens),
    outputReserveTokens: numberText(provider.outputReserveTokens),
    inputPricePerMillion: numberText(provider.inputPricePerMillion),
    outputPricePerMillion: numberText(provider.outputPricePerMillion),
    cachedInputPricePerMillion: numberText(provider.cachedInputPricePerMillion),
    apiKeyEnv: provider.apiKeyEnv,
    apiKeyFile: provider.apiKeyFile,
    key: "",
    isNew: false,
    originalId: provider.id,
  };
}

/** 整个快照 → 草稿数组。 */
export function toDrafts(snapshot: AiSettingsSnapshot): ProviderDraft[] {
  return snapshot.providers.map(toDraft);
}

/**
 * 切分模型列表文本。
 *
 * 支持换行、英文逗号、中文顿号三种写法：用户从文档里复制一行
 * `a,b,c` 或 `a、b、c` 都能直接粘进来。结果去空白、去空项、去重。
 */
export function splitList(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.split(/[\n,、]+/)) {
    const item = raw.trim();
    if (item === "" || out.includes(item)) continue;
    out.push(item);
  }
  return out;
}

/** 新增一条草稿：ID 自动避让已有值，默认走 openai 兼容协议。 */
export function newProviderDraft(drafts: ProviderDraft[]): ProviderDraft {
  const existing = new Set(drafts.map((draft) => draft.id.trim()));
  let index = drafts.length + 1;
  while (existing.has(`provider-${index}`)) {
    index += 1;
  }
  const id = `provider-${index}`;
  return {
    id,
    label: id,
    kind: "openai",
    baseUrl: "",
    modelsText: "",
    defaultModel: "",
    vision: "auto",
    maxTokens: DEFAULT_MAX_TOKENS,
    contextWindowTokens: "",
    outputReserveTokens: "",
    inputPricePerMillion: "",
    outputPricePerMillion: "",
    cachedInputPricePerMillion: "",
    apiKeyEnv: "RC_AI_API_KEY",
    apiKeyFile: "",
    key: "",
    isNew: true,
    originalId: "",
  };
}

/** 空串 → null；其余按浮点数解析，非法时返回 undefined 交给校验报错。 */
function parseOptionalNumber(text: string): number | null | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  const value = Number(trimmed);
  return Number.isFinite(value) ? value : undefined;
}

/** 正整数解析：空串回落到兜底值，非法时返回 undefined。 */
function parsePositiveInt(text: string, fallback: number): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return fallback;
  const value = Number(trimmed);
  if (!Number.isFinite(value) || !Number.isInteger(value) || value <= 0) return undefined;
  return value;
}

/**
 * 草稿 → 保存入参。
 *
 * 调用前必须已经跑过 [`validateDrafts`]（预算另有 [`validateBudget`]）；本函数
 * 不重复报错，非法数字会退化成 `null`（后端视为未配置），避免因为一条坏输入
 * 整页保存失败。预算四项整块透传，由调用方用 `budgetPayload` 折成数字。
 */
export function toPayload(
  drafts: ProviderDraft[],
  defaultProvider: string,
  removedIds: string[],
  budget: AiBudgetSettings,
): AiSettingsSavePayload {
  const providers: AiProviderSaveInput[] = drafts.map((draft) => {
    const models = splitList(draft.modelsText);
    const requestedDefault = draft.defaultModel.trim();
    return {
      id: draft.id.trim(),
      label: draft.label.trim() || draft.id.trim(),
      kind: draft.kind,
      baseUrl: draft.baseUrl.trim(),
      models,
      defaultModel: models.includes(requestedDefault) ? requestedDefault : (models[0] ?? ""),
      maxTokens: parsePositiveInt(draft.maxTokens, Number(DEFAULT_MAX_TOKENS)) ?? Number(DEFAULT_MAX_TOKENS),
      contextWindowTokens: nullable(parseOptionalNumber(draft.contextWindowTokens)),
      outputReserveTokens: nullable(parseOptionalNumber(draft.outputReserveTokens)),
      inputPricePerMillion: nullable(parseOptionalNumber(draft.inputPricePerMillion)),
      outputPricePerMillion: nullable(parseOptionalNumber(draft.outputPricePerMillion)),
      cachedInputPricePerMillion: nullable(parseOptionalNumber(draft.cachedInputPricePerMillion)),
      vision: fromVisionMode(draft.vision),
      apiKeyEnv: draft.apiKeyEnv,
      apiKeyFile: draft.apiKeyFile,
      key: draft.key.trim(),
    };
  });

  const trimmedDefault = defaultProvider.trim();
  const effectiveDefault = providers.some((item) => item.id === trimmedDefault)
    ? trimmedDefault
    : (providers[0]?.id ?? "");

  return {
    providers,
    defaultProvider: effectiveDefault,
    removedIds: uniqueIds(removedIds),
    budget,
  };
}

/** `undefined`（解析失败）统一折成 null，保证 JSON 结构稳定。 */
function nullable(value: number | null | undefined): number | null {
  return typeof value === "number" ? value : null;
}

/**
 * 保存前校验，返回中文错误清单；空数组表示可以提交。
 *
 * 规则与后端 `parse_providers` 对齐：ID 非空且唯一、BaseUrl 非空、模型至少一项；
 * 数字字段填了就必须合法，不把用户的笔误静默吃掉。
 */
export function validateDrafts(drafts: ProviderDraft[]): string[] {
  const errors: string[] = [];
  if (drafts.length === 0) {
    errors.push("至少保留一个供应商");
    return errors;
  }

  const seen = new Set<string>();
  for (const draft of drafts) {
    const id = draft.id.trim();
    if (id === "") {
      errors.push("供应商 ID 不能为空");
      continue;
    }
    if (seen.has(id)) {
      errors.push(`供应商 ID「${id}」重复`);
    }
    seen.add(id);

    if (draft.baseUrl.trim() === "") {
      errors.push(`供应商「${id}」缺少接口地址`);
    }
    if (splitList(draft.modelsText).length === 0) {
      errors.push(`供应商「${id}」至少要填一个模型`);
    }

    const maxTokens = parsePositiveInt(draft.maxTokens, Number(DEFAULT_MAX_TOKENS));
    if (maxTokens === undefined) {
      errors.push(`供应商「${id}」的单次回复上限必须是正整数`);
    }

    const numericFields: Array<[string, string, boolean]> = [
      ["上下文窗口", draft.contextWindowTokens, true],
      ["输出预留", draft.outputReserveTokens, true],
      ["输入价格", draft.inputPricePerMillion, false],
      ["输出价格", draft.outputPricePerMillion, false],
      ["缓存输入价格", draft.cachedInputPricePerMillion, false],
    ];
    for (const [label, text, integerOnly] of numericFields) {
      const parsed = parseOptionalNumber(text);
      if (parsed === undefined) {
        errors.push(`供应商「${id}」的${label}不是有效数字`);
        continue;
      }
      if (parsed !== null && integerOnly && (!Number.isInteger(parsed) || parsed <= 0)) {
        errors.push(`供应商「${id}」的${label}必须是正整数`);
      }
      if (parsed !== null && !integerOnly && parsed < 0) {
        errors.push(`供应商「${id}」的${label}不能是负数`);
      }
    }
  }
  return errors;
}
