//! 停止原因与单轮费用的展示规则：纯函数，组件只负责摆放位置。
//!
//! 状态胶囊回答「结果如何」，停止原因回答「为什么停」。正常结束不显示原因，
//! 否则每轮都多一枚「正常结束」，把真正的异常淹掉。

import type { ChatRunState, StopReason } from "../../../lib/aiRunTypes.ts";
import { isTerminal } from "../../../lib/ai/runEvents.ts";

/** 停止原因的界面色调：warning=可继续但要留意，danger=失败，idle=用户主动停。 */
export type StopReasonTone = "warning" | "danger" | "idle";

/** 停止原因 → 中文短标签；直接放进胶囊，不拼句子。 */
export function stopReasonLabel(reason: StopReason | null | undefined): string {
  switch (reason) {
    case "max_turns":
      return "达到轮次上限";
    case "max_tokens":
      return "达到 token 上限";
    case "max_wallclock":
      return "达到时限";
    case "loop_detected":
      return "检测到循环";
    case "provider_error":
      return "供应商错误";
    case "cancelled":
      return "已取消";
    case "completed":
      return "正常结束";
    default:
      // 老服务端不带该字段；真出现未知值也照实显示，便于发现后端新增枚举。
      return "结束原因未知";
  }
}

/**
 * 是否值得显示停止原因。
 *
 * 缺省与正常结束都不显示：前者没有信息，后者由状态胶囊已经表达。
 */
export function shouldShowStopReason(reason: StopReason | null | undefined): boolean {
  if (!reason) return false;
  return reason !== "completed";
}

/** 停止原因 → 色调；未列出的异常原因默认按 warning 处理，让操作员看一眼。 */
export function stopReasonTone(reason: StopReason | null | undefined): StopReasonTone {
  switch (reason) {
    case "provider_error":
      return "danger";
    case "cancelled":
      return "idle";
    default:
      return "warning";
  }
}

/** 色调 → 胶囊类名；集中在这里，组件不再写条件分支。 */
export function stopReasonClass(tone: StopReasonTone): string {
  switch (tone) {
    case "danger":
      return "bg-danger-soft text-danger-strong";
    case "idle":
      return "bg-surface-3 text-text-3";
    default:
      return "bg-warning-soft text-warning";
  }
}

/**
 * 本轮估算费用（美元）；不可信时返回 null。
 *
 * 与 Cline 的 isTaskCostAvailable 同一口径：只有终态且费用大于 0 才显示。
 * 不渲染 $0.0000 —— 那通常意味着没有配置单价，而不是真的免费。
 */
export function turnCostUsd(state: ChatRunState): number | null {
  if (!isTerminal(state.status)) return null;
  const raw = state.usage?.estimated_cost_usd ?? 0;
  const cost = Number.isFinite(raw) ? raw : 0;
  return cost > 0 ? cost : null;
}
