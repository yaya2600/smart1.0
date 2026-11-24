//! 右侧面板的「上下文来源」条：五个固定来源，可折叠。
//!
//! 五个来源按产品口径固定为：当前会话 / 选中文件 / 选中日志 / 最近知识条目 /
//! 当前远程目标。选中项由面板转交给对话主体显示，并作为运行入参一并发送；
//! 后端 `ai_run` 接收 attached_context，所以这里要把用户选中的对象一并送进运行层。
//!
//! 数据入口是 window 自定义事件 `smartlink:ai-context`，detail 形状：
//! `{ kind: AiContextKind; label: string; payload?: unknown }`。
//! 同一 kind 再次到达时覆盖旧项，避免同一来源挂多个过期值；
//! label 为空串表示清除该 kind（用户取消多选或列表变空），detail 形状不变，来源页面无需新增字段。

import { useState } from "react";
import {
  IconChevronDown,
  IconClose,
  IconFile,
  IconGraph,
  IconList,
  IconMonitor,
  IconTerminal,
} from "../icons.tsx";

/** 上下文来源枚举；顺序即界面顺序，也是事件 detail.kind 的合法取值。 */
export const AI_CONTEXT_KINDS = ["session", "file", "log", "knowledge", "remote"] as const;

/** 单个来源的判别值。 */
export type AiContextKind = (typeof AI_CONTEXT_KINDS)[number];

/** 五个来源的中文名；对话主体的上下文带也复用这份文案。 */
export const AI_CONTEXT_KIND_LABELS: Record<AiContextKind, string> = {
  session: "当前会话",
  file: "选中文件",
  log: "选中日志",
  knowledge: "最近知识条目",
  remote: "当前远程目标",
};

/** 一条已选中的上下文；随后续指令一起送给 AI 运行层。 */
export interface AttachedContextItem {
  /** 来源类别；同一类别在面板里只保留一条。 */
  kind: AiContextKind;
  /** 界面展示文本，例如文件名、日志行号或目标名；空串表示清除该 kind，不会生成空 chip。 */
  label: string;
  /** 来源方附带的原始数据；原样透传给运行层，当前不做结构化解析。 */
  payload?: unknown;
}

/** 判断任意值是否为合法来源，供 window 事件做 type guard。 */
export function isAiContextKind(value: unknown): value is AiContextKind {
  return typeof value === "string" && (AI_CONTEXT_KINDS as readonly string[]).includes(value);
}

/** 来源展示元数据：中文名、图标、是否可移除。 */
const CONTEXT_SOURCES: {
  kind: AiContextKind;
  label: string;
  Icon: typeof IconList;
  removable: boolean;
}[] = [
  { kind: "session", label: AI_CONTEXT_KIND_LABELS.session, Icon: IconList, removable: false },
  { kind: "file", label: AI_CONTEXT_KIND_LABELS.file, Icon: IconFile, removable: true },
  { kind: "log", label: AI_CONTEXT_KIND_LABELS.log, Icon: IconTerminal, removable: true },
  { kind: "knowledge", label: AI_CONTEXT_KIND_LABELS.knowledge, Icon: IconGraph, removable: true },
  { kind: "remote", label: AI_CONTEXT_KIND_LABELS.remote, Icon: IconMonitor, removable: true },
];

/** 组件入参；会话标题由面板快照传入，其余四项来自已选列表。 */
export interface ContextChipsProps {
  /** 当前会话标题；会话来源常驻且不可删除。 */
  sessionLabel: string;
  /** 已选中的上下文项；同一 kind 最多一条。 */
  items: AttachedContextItem[];
  /** 删除某个来源；session 会被忽略。 */
  onRemove: (kind: AiContextKind) => void;
}

/** 上下文来源条。 */
export function ContextChips(props: ContextChipsProps) {
  // 默认展开：第一次打开面板就能看到五类来源。折叠只影响本条区域。
  const [open, setOpen] = useState(true);

  // 每个来源最多命中一条；用 Map 让渲染循环保持 O(5)。
  const byKind = new Map<AiContextKind, AttachedContextItem>();
  for (const item of props.items) byKind.set(item.kind, item);

  return (
    <div className="ai-context-chips">
      <div className="ai-context-head">
        <span>上下文来源</span>
        <button
          type="button"
          className="ai-context-head-btn"
          onClick={() => setOpen((value) => !value)}
          aria-expanded={open}
        >
          {open ? "收起" : "展开"}
          <IconChevronDown className={open ? "i-12" : "i-12 -rotate-90"} />
        </button>
      </div>

      {open ? (
        <>
          <div className="ai-context-row">
            {CONTEXT_SOURCES.map((source) => {
              // 会话来源用实时标题合成，不依赖事件是否发过。
              const value =
                source.kind === "session"
                  ? { kind: source.kind, label: props.sessionLabel || "新会话" }
                  : byKind.get(source.kind);
              const Icon = source.Icon;
              if (!value) {
                return (
                  <span key={source.kind} className="ai-context-empty" title={source.label}>
                    <Icon className="i-12" /> 未选择
                  </span>
                );
              }
              return (
                <span key={source.kind} className="ai-context-chip" title={source.label}>
                  <Icon className="i-12" />
                  <span className="ai-context-chip-label">{value.label}</span>
                  {source.removable ? (
                    <button
                      type="button"
                      className="ai-context-chip-x"
                      onClick={() => props.onRemove(source.kind)}
                      aria-label={`移除${source.label}`}
                    >
                      <IconClose className="i-12" />
                    </button>
                  ) : null}
                </span>
              );
            })}
          </div>
          <p className="ai-context-hint">上下文会随下一条指令一起发送给 AI。</p>
        </>
      ) : null}
    </div>
  );
}
