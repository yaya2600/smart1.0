//! 面板底部的工具活动条：收起 28 px 只看最近一条，展开 160 px 看三四条。
//!
//! 数据全部来自现有对话仓库快照（ai:token / agent:event 已由事件桥归并成
//! ChatRunState.tools），不新建后端通道，也不发任何请求。
//! 状态判定只看 ToolTrace.ok 与所在轮次的 RunStatus：
//! - ok === null 且轮次仍在执行 → 执行中；
//! - ok === true → 成功；
//! - ok === false → 失败；
//! - 轮次已终结但仍为 null → 无结果（工具调用没有回填）。
//!
//! 交互：点标题行切换 28 / 160 两档；按住标题行上下拖动可实时预览高度，
//! 松手后吸附到最近的一档（持久化状态只允许这两档，见 lib/panel.ts）。

import { useRef, useState, useSyncExternalStore } from "react";
import { IconChevronDown, IconRadar } from "../icons.tsx";
import { getAiChatSnapshot, subscribeAiChat } from "../../lib/aiChatStore";
import { isLiveStatus, summarizeToolInput } from "../../lib/aiRun";
import { AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED, AI_PANEL_ACTIVITY_HEIGHT_EXPANDED } from "../../lib/panel";
import type { ChatTurn } from "../../lib/ai/chatState/types.ts";
import type { ToolTrace } from "../../lib/aiRunTypes";

/** 展开态最多列出的工具调用条数；四条正好填满 160 px。 */
const MAX_ROWS = 4;

/** 拖动超过该像素才视为拖拽，否则仍按点击处理。 */
const DRAG_THRESHOLD_PX = 3;

/** 吸附中点：高于它展开，低于它收起。 */
const SNAP_MID_HEIGHT = (AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED + AI_PANEL_ACTIVITY_HEIGHT_EXPANDED) / 2;

/** 单条活动的展示状态；与 CSS 的 data-state 取值一致。 */
type ActivityState = "running" | "ok" | "failed";

/** 一条用于渲染的活动记录。 */
interface ActivityRow {
  /** 调用 id；同一轮内唯一，用作 key。 */
  callId: string;
  /** 工具名。 */
  name: string;
  /** 参数摘要，已由纯函数截断到一行。 */
  summary: string;
  /** 展示状态。 */
  state: ActivityState;
  /** 中文状态文案。 */
  label: string;
}

/** 拖动锚点；放 ref 里避免 pointermove 闭包读到旧高度。 */
interface DragAnchor {
  /** 按下时的指针纵坐标（clientY）。 */
  startY: number;
  /** 按下时的活动条高度，单位 px。 */
  startHeight: number;
  /** 拖动过程中的实时高度，单位 px。 */
  liveHeight: number;
  /** 拖动前的 body 光标，松手时还原。 */
  previousCursor: string;
  /** 拖动前的 body 文本选择设置，松手时还原。 */
  previousUserSelect: string;
}

/** 把一轮里的工具轨迹转成活动行。 */
function rowsOfTurn(turn: ChatTurn): ActivityRow[] {
  const live = isLiveStatus(turn.state.status);
  return turn.state.tools.map((tool: ToolTrace) => {
    if (tool.ok === true) {
      return {
        callId: tool.call_id,
        name: tool.name,
        summary: summarizeToolInput(tool.name, tool.input),
        state: "ok",
        label: "成功",
      };
    }
    if (tool.ok === false) {
      return {
        callId: tool.call_id,
        name: tool.name,
        summary: summarizeToolInput(tool.name, tool.input),
        state: "failed",
        label: "失败",
      };
    }
    if (live) {
      return {
        callId: tool.call_id,
        name: tool.name,
        summary: summarizeToolInput(tool.name, tool.input),
        state: "running",
        label: "执行中",
      };
    }
    return {
      callId: tool.call_id,
      name: tool.name,
      summary: summarizeToolInput(tool.name, tool.input),
      state: "failed",
      label: "无结果",
    };
  });
}

/** 活动条入参。 */
export interface ActivityStripProps {
  /** 当前高度，只取 28 或 160 两档。 */
  height: number;
  /** 切换收起 / 展开。 */
  onToggle: () => void;
}

/** 活动条本体。 */
export function ActivityStrip(props: ActivityStripProps) {
  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);

  // 拖动中的实时高度；null 表示没有在拖，直接使用 props.height。
  const [dragHeight, setDragHeight] = useState<number | null>(null);
  const dragAnchor = useRef<DragAnchor | null>(null);
  // 拖拽结束时浏览器仍会补发一次 click；用这个标记吞掉它，避免又切回原档。
  const suppressClick = useRef(false);

  // 倒序遍历：最近一轮在最上面，轮内也按调用顺序倒序，最新调用优先。
  const rows: ActivityRow[] = [];
  for (let index = snapshot.turns.length - 1; index >= 0; index -= 1) {
    const turnRows = rowsOfTurn(snapshot.turns[index]);
    for (let rowIndex = turnRows.length - 1; rowIndex >= 0; rowIndex -= 1) {
      rows.push(turnRows[rowIndex]);
      if (rows.length >= MAX_ROWS) break;
    }
    if (rows.length >= MAX_ROWS) break;
  }

  // 统计覆盖全部轮次，而不仅是可见的四条，方便判断整体健康度。
  let total = 0;
  let okCount = 0;
  let failedCount = 0;
  for (const turn of snapshot.turns) {
    for (const tool of turn.state.tools) {
      total += 1;
      if (tool.ok === true) okCount += 1;
      if (tool.ok === false) failedCount += 1;
    }
  }

  const height = dragHeight ?? props.height;
  const expanded = height > AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED;
  const latest = rows[0] ?? null;

  /** 结束拖动；commit 为 true 时把实时高度吸附到最近的一档。 */
  const finishDrag = (commit: boolean) => {
    const anchor = dragAnchor.current;
    if (anchor !== null) {
      document.body.style.cursor = anchor.previousCursor;
      document.body.style.userSelect = anchor.previousUserSelect;
    }
    dragAnchor.current = null;
    setDragHeight(null);
    if (!commit || anchor === null) {
      suppressClick.current = false;
      return;
    }
    const target =
      anchor.liveHeight >= SNAP_MID_HEIGHT
        ? AI_PANEL_ACTIVITY_HEIGHT_EXPANDED
        : AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED;
    // 当前档位与目标一致就不动，避免无意义地写一次 localStorage。
    if (target !== props.height) props.onToggle();
  };

  return (
    <div className="flex-none flex flex-col overflow-hidden border-t border-line bg-surface-2 transition-[height] duration-150" style={{ height }}>
      <button
        type="button"
        className="flex-none h-7 w-full flex items-center gap-[7px] px-2.5 border-0 bg-transparent text-text-2 text-[11px] text-left cursor-pointer hover:bg-surface-3"
        onClick={() => {
          if (suppressClick.current) {
            suppressClick.current = false;
            return;
          }
          props.onToggle();
        }}
        aria-expanded={expanded}
        title={expanded ? "收起工具活动（可拖动调整）" : "展开工具活动（可拖动调整）"}
        onPointerDown={(event) => {
          dragAnchor.current = {
            startY: event.clientY,
            startHeight: props.height,
            liveHeight: props.height,
            previousCursor: document.body.style.cursor,
            previousUserSelect: document.body.style.userSelect,
          };
          suppressClick.current = false;
          event.currentTarget.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const anchor = dragAnchor.current;
          if (anchor === null) return;
          // 活动条贴在面板底部：指针向上移动（clientY 变小）应增高。
          const delta = anchor.startY - event.clientY;
          if (Math.abs(delta) > DRAG_THRESHOLD_PX) {
            suppressClick.current = true;
            document.body.style.cursor = "row-resize";
            document.body.style.userSelect = "none";
          }
          const next = Math.min(
            AI_PANEL_ACTIVITY_HEIGHT_EXPANDED,
            Math.max(AI_PANEL_ACTIVITY_HEIGHT_COLLAPSED, anchor.startHeight + delta),
          );
          anchor.liveHeight = next;
          setDragHeight(next);
        }}
        onPointerUp={() => finishDrag(true)}
        onPointerCancel={() => finishDrag(false)}
      >
        <IconRadar className="i-12 shrink-0" />
        <span className="shrink-0">工具活动</span>
        {latest ? (
          <>
            <span className="flex-none size-1.5 rounded-full bg-text-3 data-[state=running]:bg-primary data-[state=ok]:bg-success data-[state=failed]:bg-danger" data-state={latest.state} />
            <span className="font-mono text-[11px] text-text truncate">{latest.name}</span>
            <span className="truncate">{latest.label}</span>
          </>
        ) : (
          <span className="truncate text-text-3">暂无工具调用</span>
        )}
        <span className="ml-auto text-text-3 whitespace-nowrap">
          共 {total} · 成 {okCount} · 败 {failedCount}
        </span>
        <IconChevronDown className={expanded ? "i-12 -rotate-90" : "i-12"} />
      </button>

      {expanded ? (
        <div className="flex-1 min-h-0 overflow-y-auto flex flex-col gap-0.5 px-2.5 pb-1.5">
          {rows.length === 0 ? (
            <div className="flex items-center gap-[7px] h-6 text-[11px] text-text-2 text-text-3">暂无工具调用</div>
          ) : (
            rows.map((row) => (
              <div className="flex items-center gap-[7px] h-6 text-[11px] text-text-2" key={row.callId}>
                <span className="flex-none size-1.5 rounded-full bg-text-3 data-[state=running]:bg-primary data-[state=ok]:bg-success data-[state=failed]:bg-danger" data-state={row.state} />
                <span className="font-mono text-[11px] text-text shrink-0">{row.name}</span>
                <span className="truncate">{row.summary}</span>
                <span className="ml-auto text-text-3 whitespace-nowrap">{row.label}</span>
              </div>
            ))
          )}
        </div>
      ) : null}
    </div>
  );
}
