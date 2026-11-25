//! 会话级用量头：把整段对话的 token 与费用汇总成一行，点开看逐轮明细。
//!
//! 为什么单独做一条：输入框上的上下文条只反映「最近一轮」的占用，
//! 用户想知道这个会话一共花了多少，需要把历史轮次加起来看。
//! 折叠态只用一行，不抢消息列表的注意力；明细放进原生 details，不引入弹层。

import type { ChatTurn } from "../../../lib/aiChatState";
import { compactTokens, formatCost } from "./ContextMeter";
import { CONTEXT_FULL_RATIO, CONTEXT_WARN_RATIO, contextUsageRatio } from "./composerNotices.ts";
import { formatTime } from "./format.ts";

/** 会话汇总结果；全为 0 时表示这段对话没有任何可用用量。 */
interface SessionTotals {
  /** 未命中缓存的输入 token 合计。 */
  input: number;
  /** 命中缓存的输入 token 合计。 */
  cached: number;
  /** 输出 token 合计。 */
  output: number;
  /** 估算费用合计（美元）。 */
  cost: number;
  /** 带用量的轮次数；为 0 时整块不渲染。 */
  turnsWithUsage: number;
}

/** 判断一轮是否带可用用量：四个数字全空的不算，避免空行撑开明细表。 */
function hasUsage(turn: ChatTurn): boolean {
  const usage = turn.state.usage;
  if (!usage) return false;
  const input = usage.input_tokens ?? 0;
  const cached = usage.cached_input_tokens ?? 0;
  const output = usage.output_tokens ?? 0;
  const cost = usage.estimated_cost_usd ?? 0;
  return input > 0 || cached > 0 || output > 0 || cost > 0;
}

/** 把逐轮用量累加成会话总计。 */
function summarize(turns: ChatTurn[]): SessionTotals {
  const totals: SessionTotals = { input: 0, cached: 0, output: 0, cost: 0, turnsWithUsage: 0 };
  for (const turn of turns) {
    if (!hasUsage(turn)) continue;
    const usage = turn.state.usage;
    if (!usage) continue;
    totals.input += usage.input_tokens ?? 0;
    totals.cached += usage.cached_input_tokens ?? 0;
    totals.output += usage.output_tokens ?? 0;
    totals.cost += usage.estimated_cost_usd ?? 0;
    totals.turnsWithUsage += 1;
  }
  return totals;
}

/** 会话用量头。 */
export function UsageHeader(props: { turns: ChatTurn[] }) {
  const totals = summarize(props.turns);
  // 没有一条轮次带用量时整块不渲染：老服务端不发 usage，留空行只会误导。
  if (totals.turnsWithUsage === 0) return null;

  // 预算取「最后一条带预算的轮次」：会话中途换档位时以最新档位为准。
  const budgetUsage = [...props.turns]
    .reverse()
    .map((turn) => turn.state.usage)
    .find((usage) => (usage?.effective_input_tokens ?? 0) > 0);

  // 已用上下文与 ContextMeter 同口径：未缓存输入 + 缓存命中；输出不占下一轮预算。
  const budgetUsed = (budgetUsage?.input_tokens ?? 0) + (budgetUsage?.cached_input_tokens ?? 0);
  const budget = budgetUsage?.effective_input_tokens ?? 0;
  // 与输入框上下文条同一口径：复用共享比例函数，两处不会各算一套。
  const ratio = contextUsageRatio(budgetUsage) ?? 0;
  // 超预算时条画满，百分比照实显示。
  const fillRatio = Math.min(Math.max(ratio, 0), CONTEXT_FULL_RATIO);
  // 三档颜色与输入框提示条一致：黄=接近上限，红=已超预算。
  const fillClass =
    ratio >= CONTEXT_FULL_RATIO ? "bg-danger" : ratio >= CONTEXT_WARN_RATIO ? "bg-warning" : "bg-primary";

  const detailTurns = props.turns.filter(hasUsage);

  return (
    <details className="mx-4 mt-2 rounded-md border border-line bg-surface-2 px-3 py-1.5 text-[10.5px] leading-relaxed text-text-3">
      <summary className="flex cursor-pointer list-none flex-wrap items-center gap-x-2 gap-y-1 [&::-webkit-details-marker]:hidden">
        <span className="shrink-0 font-semibold text-text-2">本会话</span>
        <span className="shrink-0 tabular-nums">输入 {compactTokens(totals.input)}</span>
        <span className="shrink-0 tabular-nums">输出 {compactTokens(totals.output)}</span>
        {/* 缓存只在有命中时出现，避免每行都挂一个 0。 */}
        {totals.cached > 0 ? (
          <span className="shrink-0 tabular-nums">缓存 {compactTokens(totals.cached)}</span>
        ) : null}
        {/* 费用为 0 表示没配置单价，不显示 "$0.0000" 以免误导。 */}
        {totals.cost > 0 ? <span className="shrink-0 tabular-nums">{formatCost(totals.cost)}</span> : null}
        {budget > 0 ? (
          <span className="flex shrink-0 items-center gap-1.5">
            <span className="h-1 w-12 overflow-hidden rounded-full bg-surface-3">
              <span
                className={`block h-full rounded-full transition-[width] ${fillClass}`}
                style={{ width: `${fillRatio * 100}%` }}
              />
            </span>
            <span className="tabular-nums">
              {compactTokens(budgetUsed)} / {compactTokens(budget)}
            </span>
          </span>
        ) : null}
        <span className="ml-auto shrink-0 text-text-3">逐轮明细</span>
      </summary>

      <div className="mt-1.5 overflow-x-auto border-t border-line pt-1.5">
        <table className="w-full border-collapse text-[10.5px]">
          <thead>
            <tr className="text-text-3">
              <th className="px-1 py-0.5 text-left font-medium">时间</th>
              <th className="px-1 py-0.5 text-right font-medium">输入</th>
              <th className="px-1 py-0.5 text-right font-medium">缓存</th>
              <th className="px-1 py-0.5 text-right font-medium">输出</th>
              <th className="px-1 py-0.5 text-right font-medium">费用</th>
            </tr>
          </thead>
          <tbody>
            {detailTurns.map((turn) => {
              const usage = turn.state.usage;
              const turnCost = usage?.estimated_cost_usd ?? 0;
              return (
                <tr key={turn.id} className="border-t border-line/60">
                  <td className="px-1 py-0.5 tabular-nums">{formatTime(turn.startedAtMs)}</td>
                  <td className="px-1 py-0.5 text-right tabular-nums">
                    {compactTokens(usage?.input_tokens ?? 0)}
                  </td>
                  <td className="px-1 py-0.5 text-right tabular-nums">
                    {compactTokens(usage?.cached_input_tokens ?? 0)}
                  </td>
                  <td className="px-1 py-0.5 text-right tabular-nums">
                    {compactTokens(usage?.output_tokens ?? 0)}
                  </td>
                  <td className="px-1 py-0.5 text-right tabular-nums">
                    {turnCost > 0 ? formatCost(turnCost) : "—"}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </details>
  );
}
