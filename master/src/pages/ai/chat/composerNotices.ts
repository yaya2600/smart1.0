//! 输入框上方的系统提示条：目前只有「上下文将满 / 已超预算」这一个来源。
//!
//! 比例口径必须与 ContextMeter 完全一致，否则会出现「进度条已经变黄、
//! 提示条却还没出现」的两处漂移，所以把阈值与算法都收在这里，两边共用。
//! 排队指令另有 QueueTray 常驻展示，这里不再重复报数。

import type { UsageSummary } from "../../../lib/aiRunTypes";

/** 占用达到该比例开始提醒；取 Cline 的 80% 经验值。 */
export const CONTEXT_WARN_RATIO = 0.8;

/** 占用达到该比例视为超预算，下一条指令大概率被截断。 */
export const CONTEXT_FULL_RATIO = 1;

/**
 * 上下文占用的唯一口径：未缓存输入 + 缓存命中，占本轮有效输入预算的比例。
 * 没有预算（老服务端不发 usage）时返回 null，调用方按「不显示」处理。
 */
export function contextUsageRatio(usage?: UsageSummary): number | null {
  if (!usage) return null;
  const total = usage.effective_input_tokens ?? 0;
  if (total <= 0) return null;
  const used = (usage.input_tokens ?? 0) + (usage.cached_input_tokens ?? 0);
  // 负数只可能来自脏数据，按 0 处理，避免界面出现负百分比。
  return Math.max(used, 0) / total;
}

/** 提示条色调：warn 黄=接近上限，danger 红=已超预算。 */
export type ComposerNoticeTone = "warn" | "danger";

/** 提示条右侧动作；只用仓库里已有的操作，不新增后端接口。 */
export type ComposerNoticeAction = "newConversation";

/** 一条系统提示。 */
export interface ComposerNotice {
  /** 稳定 key：同一来源只出一条，React 列表也不会抖动。 */
  key: string;
  /** 决定边框与底色。 */
  tone: ComposerNoticeTone;
  /** 正文，百分比已经算好。 */
  text: string;
  /** 可点动作；缺省时只展示文案。 */
  action?: ComposerNoticeAction;
}

/** 按最近一轮用量生成提示条；无用量、无预算或未达阈值时返回空数组。 */
export function buildComposerNotices(usage?: UsageSummary): ComposerNotice[] {
  const ratio = contextUsageRatio(usage);
  if (ratio === null || ratio < CONTEXT_WARN_RATIO) return [];
  const percent = Math.round(ratio * 100);

  if (ratio >= CONTEXT_FULL_RATIO) {
    return [
      {
        key: "context-full",
        tone: "danger",
        text: `上下文已用 ${percent}%，超出预算后下一条可能被截断`,
        action: "newConversation",
      },
    ];
  }

  return [
    {
      key: "context-warn",
      tone: "warn",
      text: `上下文已用 ${percent}%，接近预算上限`,
      action: "newConversation",
    },
  ];
}
