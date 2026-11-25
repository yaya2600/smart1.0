//! 输入框上方的系统提示条：上下文占用与 AI 状态两类。
//!
//! 比例口径必须与 ContextMeter 完全一致，否则会出现「进度条已经变黄、
//! 提示条却还没出现」的两处漂移，所以把阈值与算法都收在这里，两边共用。
//! AI 配置类问题（没供应商、缺密钥、读取失败）也走同一条通道：
//! 对话页不再有独立的首次配置卡，问题一律出现在输入框上方这段会话里。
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

/** 提示条色调：warn 黄=需要处理但还能用，danger 红=功能受阻。 */
export type ComposerNoticeTone = "warn" | "danger";

/** 提示条右侧动作；都是仓库里已有的入口，不新增后端接口。 */
export type ComposerNoticeAction = "newConversation" | "openModelSettings" | "retryStatus";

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

/**
 * 对话页算好的 AI 状态。
 *
 * 布尔值由页面统一推导后传进来，提示条只负责翻成中文，
 * 避免「页面认为不可用、提示条认为可用」这类口径分叉。
 */
export interface AiStatusInput {
  /** 设置里没有任何可用供应商。 */
  aiUnavailable: boolean;
  /** 当前供应商缺少密钥。 */
  providerUnavailable: boolean;
  /** 读取 AI 状态失败的错误文案；null 表示读取正常。 */
  statusError: string | null;
}

/** 把 AI 状态翻译成提示条；状态正常时返回空数组。 */
function buildStatusNotices(status: AiStatusInput): ComposerNotice[] {
  const notices: ComposerNotice[] = [];
  if (status.aiUnavailable) {
    notices.push({
      key: "ai-unavailable",
      tone: "warn",
      text: "还没有可用的 LLM 供应商，在「设置 · 模型」里添加后即可开始对话",
      action: "openModelSettings",
    });
  }
  if (status.providerUnavailable) {
    notices.push({
      key: "provider-missing-key",
      tone: "warn",
      text: "当前供应商缺少 API key，换个供应商或在设置里补上",
      action: "openModelSettings",
    });
  }
  if (status.statusError) {
    notices.push({
      key: "ai-status-error",
      tone: "danger",
      text: `读取 AI 状态失败：${status.statusError}`,
      action: "retryStatus",
    });
  }
  return notices;
}

/** 按 AI 状态与最近一轮用量生成提示条；无事可报时返回空数组。 */
export function buildComposerNotices(usage?: UsageSummary, status?: AiStatusInput): ComposerNotice[] {
  // 配置问题排在前面：它决定「能不能发」，比上下文余量更紧急。
  const notices = status ? buildStatusNotices(status) : [];

  const ratio = contextUsageRatio(usage);
  if (ratio === null || ratio < CONTEXT_WARN_RATIO) return notices;
  const percent = Math.round(ratio * 100);

  if (ratio >= CONTEXT_FULL_RATIO) {
    notices.push({
      key: "context-full",
      tone: "danger",
      text: `上下文已用 ${percent}%，超出预算后下一条可能被截断`,
      action: "newConversation",
    });
    return notices;
  }

  notices.push({
    key: "context-warn",
    tone: "warn",
    text: `上下文已用 ${percent}%，接近预算上限`,
    action: "newConversation",
  });
  return notices;
}
