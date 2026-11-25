//! 输入框上方的上下文占用条：用 done 事件带回的用量摘要算「已用 / 预算」。
//!
//! 只做展示，不向后端要数据，也不缓存到本地以外的任何地方。
//! 老服务端不发 usage、历史轮次也可能缺这一项，此时整块不渲染，
//! 不留一条 0% 的空条占位。

import type { UsageSummary } from "../../../lib/aiRunTypes";
import { CONTEXT_FULL_RATIO, CONTEXT_WARN_RATIO, contextUsageRatio } from "./composerNotices.ts";

/** 把 token 数压成一行能放下的写法：千位以上用 k，保留一位小数。 */
export function compactTokens(value: number): string {
  if (value < 1000) return String(value);
  const scaled = value / 1000;
  // 整千不显示 .0，避免 "128.0k" 这种多余精度。
  return Number.isInteger(scaled) ? `${scaled}k` : `${scaled.toFixed(1)}k`;
}

/** 费用格式化：小额保留四位，避免 "$0.00" 看不出花了钱。 */
export function formatCost(value: number): string {
  return `$${value < 1 ? value.toFixed(4) : value.toFixed(2)}`;
}

/** 上下文占用条的入参。 */
export interface ContextMeterProps {
  /** 最近一轮的用量摘要；缺失时整块不渲染。 */
  usage?: UsageSummary;
}

/** 上下文占用条。 */
export function ContextMeter(props: ContextMeterProps) {
  const usage = props.usage;
  if (!usage) return null;

  // 已用上下文按「未缓存输入 + 缓存命中」估算；输出不占下一轮的输入预算。
  const input = usage.input_tokens ?? 0;
  const cached = usage.cached_input_tokens ?? 0;
  const output = usage.output_tokens ?? 0;
  const used = input + cached;
  const total = usage.effective_input_tokens ?? 0;
  const cost = usage.estimated_cost_usd ?? 0;

  // 一个可用数字都没有时不渲染：既没有占用也没有费用，条本身没有信息量。
  if (used === 0 && total === 0 && output === 0 && cost <= 0) return null;

  // 分母缺失时只显示绝对数，不画进度条，避免出现 0/0 的假百分比。
  // 比例口径与输入框提示条共用 contextUsageRatio，两处不会漂移。
  const ratio = contextUsageRatio(usage) ?? 0;
  const percent = Math.round(ratio * 100);
  // 超预算时条画满，但百分比照实显示，让人知道超了多少。
  const fillRatio = Math.min(Math.max(ratio, 0), CONTEXT_FULL_RATIO);

  const fillClass =
    ratio >= CONTEXT_FULL_RATIO ? "bg-danger" : ratio >= CONTEXT_WARN_RATIO ? "bg-warning" : "bg-primary";

  // 悬浮明细：把所有拿到手的数字列全，界面主行只留最关键的占用比例。
  const detailParts = [
    usage.tier ? `档位 ${usage.tier}` : null,
    `输入 ${input.toLocaleString("en-US")}`,
    cached > 0 ? `缓存命中 ${cached.toLocaleString("en-US")}` : null,
    `输出 ${output.toLocaleString("en-US")}`,
    total > 0 ? `预算 ${total.toLocaleString("en-US")}` : null,
    cost > 0 ? `估算成本 ${formatCost(cost)}` : null,
  ].filter(Boolean);

  return (
    <div className="flex items-center gap-2 px-0.5 text-[10.5px] text-text-3" title={detailParts.join(" · ")}>
      <span className="shrink-0">上下文</span>
      {total > 0 ? (
        <span className="h-1 w-16 shrink-0 overflow-hidden rounded-full bg-surface-3">
          <span
            className={`block h-full rounded-full transition-[width] ${fillClass}`}
            style={{ width: `${fillRatio * 100}%` }}
          />
        </span>
      ) : null}
      <span className="shrink-0 tabular-nums">
        {total > 0
          ? `${compactTokens(used)} / ${compactTokens(total)} · ${percent}%`
          : `已用 ${compactTokens(used)}`}
      </span>
      {/* 费用为 0 表示没有配置单价，不显示 "$0.00" 以免误导。 */}
      {cost > 0 ? <span className="ml-auto shrink-0 tabular-nums">{formatCost(cost)}</span> : null}
    </div>
  );
}
