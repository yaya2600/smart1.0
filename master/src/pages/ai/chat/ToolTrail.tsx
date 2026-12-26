//! 工具轨迹：把一轮里的多次工具调用收进一个可折叠的「执行过程」块。
//!
//! 抄 OpenHands 的 group-events 做法：连续工具调用不逐条平铺，
//! 先给一行总览（步数、失败数、当前进度），要看细节再展开。
//! 长任务动辄十几步，平铺会把正文挤到屏幕外。
//!
//! 开合规则：
//! - 出现执行中的工具时自动展开，让人看得见正在跑什么；
//! - 全部结束 1 秒后自动收起（与 ReasoningBlock 同一节奏）；
//! - 用户手动开合过一次就不再自动干预。

import { useEffect, useRef, useState } from "react";
import { IconChevronDown } from "../../../components/icons";
import { summarizeToolInput, toolResultText } from "../../../lib/aiRun";
import type { ToolTrace } from "../../../lib/aiRunTypes";
import { extractToolSessionTarget, requestWorkbenchJump } from "../../../lib/toolJumpTarget";

/** 工具调用三态的圆点与标签配色。 */
const TOOL_STATE = {
  running: { dot: "bg-primary animate-pulse", tag: "bg-surface-3 text-text-3", label: "执行中" },
  ok: { dot: "bg-success", tag: "bg-success-soft text-success", label: "成功" },
  error: { dot: "bg-danger", tag: "bg-danger-soft text-danger-strong", label: "失败" },
} as const;

/** 结束后自动收起的延迟，单位毫秒；与思考折叠区保持一致。 */
const AUTO_COLLAPSE_DELAY_MS = 1000;

/** 工具轨迹入参。 */
export interface ToolTrailProps {
  /** 按出现顺序排列的工具调用。 */
  tools: ToolTrace[];
}

/** 工具轨迹块；没有调用时整块不渲染。 */
export function ToolTrail(props: ToolTrailProps) {
  const { tools } = props;
  const runningCount = tools.filter((tool) => tool.ok === null).length;
  const failedCount = tools.filter((tool) => tool.ok === false).length;
  const running = runningCount > 0;

  // 初始：有执行中的就展开，历史轮次直接折叠。
  const [open, setOpen] = useState(running);
  // 用户手动开合过之后，自动展开 / 收起都让路。
  const manualRef = useRef(false);

  // 新工具开始执行时展开，除非用户自己关掉了。
  useEffect(() => {
    if (running && !manualRef.current) setOpen(true);
  }, [running]);

  // 全部结束后延时收起；用户手动开过就保持原样。
  useEffect(() => {
    if (running || manualRef.current) return;
    const timer = window.setTimeout(() => {
      if (!manualRef.current) setOpen(false);
    }, AUTO_COLLAPSE_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [running]);

  if (tools.length === 0) return null;

  const headline = running ? `执行过程 · 第 ${tools.length} 步进行中` : `执行过程 · ${tools.length} 步`;

  return (
    <details
      className="group mt-2 rounded-sm border border-line bg-surface"
      open={open}
      // 受控模式下自己翻转状态，并记下「用户动过」；preventDefault 避免原生再翻一次。
      onClick={(event) => {
        const summary = (event.target as HTMLElement).closest("summary");
        // 只有本层 summary 才归本层管；点内层步骤的 summary 不能把整块收起。
        if (!summary || summary.parentElement !== event.currentTarget) return;
        event.preventDefault();
        manualRef.current = true;
        setOpen((value) => !value);
      }}
    >
      <summary className="flex cursor-pointer list-none items-center gap-2 px-2.5 py-1.5 [&::-webkit-details-marker]:hidden">
        <span
          className={`size-1.5 shrink-0 rounded-full ${running ? TOOL_STATE.running.dot : failedCount > 0 ? TOOL_STATE.error.dot : TOOL_STATE.ok.dot}`}
        />
        <span className="min-w-0 flex-1 truncate text-[11px] font-semibold text-text-2">{headline}</span>
        {/* 失败数单独标红，折叠状态下也能一眼看到有问题。 */}
        {failedCount > 0 ? (
          <span className="shrink-0 rounded-full bg-danger-soft px-1.5 py-px text-[11px] font-semibold leading-none text-danger-strong">
            {failedCount} 失败
          </span>
        ) : null}
        <IconChevronDown className="i-12 shrink-0 text-text-3 transition-transform group-open:rotate-180" />
      </summary>

      <div className="space-y-1.5 border-t border-line px-2 py-2">
        {tools.map((tool, index) => {
          // 三态归一：null=执行中，true=成功，false=失败。
          const state = tool.ok === null ? TOOL_STATE.running : tool.ok ? TOOL_STATE.ok : TOOL_STATE.error;
          const jumpTarget = extractToolSessionTarget(tool);
          return (
            // call_id 由服务端生成，同时充当列表 key 与结果回填的关联键。
            <details
              className="group/item rounded-sm border border-line bg-surface-2 px-2 py-1.5"
              key={tool.call_id}
            >
              <summary className="flex cursor-pointer list-none items-center gap-2 [&::-webkit-details-marker]:hidden">
                <span className={`size-1.5 shrink-0 rounded-full ${state.dot}`} />
                {/* 序号让人对得上「第几步」，比纯工具名更好数。 */}
                <span className="shrink-0 rounded-sm bg-surface-3 px-1 text-[11px] font-semibold leading-4 text-text-3">
                  {index + 1}
                </span>
                <span className="shrink-0 font-mono text-[11px] font-semibold text-primary">
                  {tool.name || "工具"}
                </span>
                <span className="min-w-0 flex-1 truncate text-[11px] text-text-3">
                  {summarizeToolInput(tool.name, tool.input)}
                </span>
                {jumpTarget ? (
                  <button
                    type="button"
                    className="shrink-0 rounded-sm border border-accent-line bg-accent-soft px-1.5 py-0.5 text-[10px] font-medium text-accent-strong hover:bg-accent hover:text-primary-foreground"
                    onClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      requestWorkbenchJump(jumpTarget);
                    }}
                    title="打开工作台并切到该会话"
                  >
                    切到会话
                  </button>
                ) : null}
                <span
                  className={`shrink-0 rounded-full px-1.5 py-px text-[11px] font-semibold leading-none ${state.tag}`}
                >
                  {state.label}
                </span>
                <IconChevronDown className="i-12 shrink-0 text-text-3 transition-transform group-open/item:rotate-180" />
              </summary>
              <pre className="mt-2 max-h-[240px] overflow-auto whitespace-pre-wrap break-words rounded-sm bg-surface-3 p-2 font-mono text-[11px] leading-relaxed text-text-2">
                {toolResultText(tool.content ?? tool.input)}
              </pre>
            </details>
          );
        })}
      </div>
    </details>
  );
}
