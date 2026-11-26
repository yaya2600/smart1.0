// AI 预算的草稿层：快照 ↔ 输入框文本 ↔ 保存入参。
//
// 与 draft.ts 分开的原因：供应商草稿已接近单文件 300 非空行的上限，而预算
// 只有四个字段，单独一页更清楚，也避免两套校验互相牵连。所有函数都是纯函数，
// 界面只负责把返回值塞进 state，便于单测。
//
// 单位口径：两个 token 字段是「token 个数」，费用是「美元」，与后端
// `AiBudgetConfig` 完全一致，不做任何换算。

import {
  DEFAULT_AI_BUDGET,
  type AiBudgetSettings,
  type AiBudgetTier,
} from "../../lib/aiSettingsApi.ts";

/** 档位下拉项：三档固定，顺序即界面顺序；数字来自 `ai-core/src/budget.rs`。 */
export const BUDGET_TIER_OPTIONS: ReadonlyArray<{
  /** 落库值，必须与后端白名单一致 */
  value: AiBudgetTier;
  /** 下拉展示文案 */
  label: string;
  /** 适用场景提示 */
  hint: string;
}> = [
  { value: "standard", label: "标准（128k）", hint: "日常单目标调查" },
  { value: "extended", label: "扩展（400k）", hint: "大结果汇总、跨目标对比" },
  { value: "deep", label: "深读（1M）", hint: "长链任务；单价高的模型注意费用" },
];

/** 预算四项的编辑草稿；数字统一用字符串，空串代表「未填 / 不限」。 */
export interface BudgetDraft {
  /** 默认档位；决定单次请求可用的上下文窗口 */
  contextTier: AiBudgetTier;
  /** 上下文窗口硬上限（token）；空串回落默认值 */
  maxContextTokens: string;
  /** 单轮累计 token 上限；空串回落默认值 */
  maxRunTokens: string;
  /** 单轮费用上限（美元）；空串=不限 */
  maxRunCostUsd: string;
}

/** 数字 → 输入框文本；null 或非有限值渲染成空串。 */
function numberText(value: number | null): string {
  return typeof value === "number" && Number.isFinite(value) ? String(value) : "";
}

/** 快照里的预算 → 草稿。 */
export function toBudgetDraft(budget: AiBudgetSettings): BudgetDraft {
  return {
    contextTier: budget.contextTier,
    maxContextTokens: numberText(budget.maxContextTokens),
    maxRunTokens: numberText(budget.maxRunTokens),
    maxRunCostUsd: numberText(budget.maxRunCostUsd),
  };
}

/** 首屏占位：后端回执还没到之前用默认值，避免输入框闪成空白。 */
export function emptyBudgetDraft(): BudgetDraft {
  return toBudgetDraft(DEFAULT_AI_BUDGET);
}

/** 正整数解析：空串回落到兜底值（与后端一致），非法时返回 undefined。 */
function positiveInteger(text: string, fallback: number): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return fallback;
  const value = Number(trimmed);
  if (!Number.isFinite(value) || !Number.isInteger(value) || value <= 0) return undefined;
  return value;
}

/** 费用解析：空串=不限（null），负数或非数字返回 undefined。 */
function optionalCost(text: string): number | null | undefined {
  const trimmed = text.trim();
  if (trimmed === "") return null;
  const value = Number(trimmed);
  if (!Number.isFinite(value) || value < 0) return undefined;
  return value;
}

/**
 * 草稿 → 保存入参。
 *
 * 调用前必须已跑过 [`validateBudget`]；非法数字退化成兜底值，避免一条坏输入
 * 让整页保存失败。两个 token 上限不接受空串：后端把 0 视为非法，会卡住保存。
 */
export function budgetPayload(draft: BudgetDraft): AiBudgetSettings {
  return {
    contextTier: draft.contextTier,
    maxContextTokens:
      positiveInteger(draft.maxContextTokens, DEFAULT_AI_BUDGET.maxContextTokens) ??
      DEFAULT_AI_BUDGET.maxContextTokens,
    maxRunTokens:
      positiveInteger(draft.maxRunTokens, DEFAULT_AI_BUDGET.maxRunTokens) ??
      DEFAULT_AI_BUDGET.maxRunTokens,
    maxRunCostUsd: optionalCost(draft.maxRunCostUsd) ?? null,
  };
}

/** 保存前校验，返回中文错误清单；空数组表示可以提交。 */
export function validateBudget(draft: BudgetDraft): string[] {
  const errors: string[] = [];
  if (!BUDGET_TIER_OPTIONS.some((option) => option.value === draft.contextTier)) {
    errors.push("上下文档位必须是标准 / 扩展 / 深读之一");
  }
  if (positiveInteger(draft.maxContextTokens, DEFAULT_AI_BUDGET.maxContextTokens) === undefined) {
    errors.push("上下文窗口上限必须是正整数");
  }
  if (positiveInteger(draft.maxRunTokens, DEFAULT_AI_BUDGET.maxRunTokens) === undefined) {
    errors.push("单轮 token 上限必须是正整数");
  }
  if (optionalCost(draft.maxRunCostUsd) === undefined) {
    errors.push("单轮费用上限必须是不小于 0 的美元数字，留空表示不限");
  }
  return errors;
}
