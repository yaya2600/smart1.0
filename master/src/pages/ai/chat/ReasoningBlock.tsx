//! 模型思考流的折叠区：流式期间默认展开，结束后自动收起一次。
//!
//! 思考文本只做纯文本展示，不走 Markdown —— 推理里经常出现半截代码围栏和
//! 星号，按 Markdown 渲染会闪烁出奇怪的样式。收起后标题保留耗时与字数，
//! 让操作员事后能判断这轮模型思考了多久。
//!
//! 展开态按轮次 id 记忆在进程内（reasoningExpansion）：切页面再回来、
//! 或者同一条消息重渲染，都不会把用户手动点开/收起的块重置回默认。

import { useEffect, useRef, useState } from "react";

import { IconChevronDown } from "../../../components/icons";
import { readReasoningExpansion, writeReasoningExpansion } from "./reasoningExpansion";

/** 流式结束到自动收起的延迟（毫秒）；留一眼扫完尾段的时间。 */
const AUTO_CLOSE_DELAY_MS = 1000;

/** 展开区的最大高度（像素）；超出后内部滚动，不把正文顶出屏幕。 */
const CONTENT_MAX_HEIGHT_PX = 200;

/** 单轮思考折叠区的入参。 */
export interface ReasoningBlockProps {
  /** 轮次 id；用作展开态记忆的键。 */
  turnId: string;
  /** 已累积的思考文本；空串时整块不渲染。 */
  text: string;
  /** 本轮是否仍在流式输出；true → false 时触发一次自动收起。 */
  streaming: boolean;
}

/** 秒数保留一位小数，避免 0 秒这种没有信息量的标题。 */
function formatSeconds(durationMs: number): string {
  const seconds = durationMs / 1000;
  return seconds < 10 ? seconds.toFixed(1) : String(Math.round(seconds));
}

/** 单轮思考折叠区。 */
export function ReasoningBlock(props: ReasoningBlockProps) {
  const { turnId, text, streaming } = props;

  // 展开态优先级：用户上次的选择 > 流式默认展开 > 历史默认折叠。
  const [open, setOpen] = useState(() => readReasoningExpansion(turnId) ?? streaming);
  // 首个思考字符到达的时刻；用于在结束时算出真实耗时。
  const startedAtRef = useRef<number | null>(null);
  // 结束时冻结的耗时；null 表示尚未结束或本轮是从历史恢复的。
  const [durationMs, setDurationMs] = useState<number | null>(null);
  // 自动收起只做一次，防止用户手动重新展开后又被收起。
  const hasAutoClosed = useRef(false);
  // 本次挂载是否真的见过流式：历史轮次挂载时不能触发「结束自动收起」。
  const hasStreamed = useRef(streaming);
  // 展开区滚动容器；流式期间钉在底部，显示最新一段思考。
  const contentRef = useRef<HTMLDivElement>(null);

  // 计时从第一个思考字符开始，而不是组件挂载：空轮次不占用时长。
  useEffect(() => {
    if (text && startedAtRef.current === null) {
      startedAtRef.current = Date.now();
    }
  }, [text]);

  // 流式结束的瞬间冻结耗时；历史恢复的轮次没有起点，保持 null。
  useEffect(() => {
    if (streaming || startedAtRef.current === null || durationMs !== null) return;
    setDurationMs(Date.now() - startedAtRef.current);
  }, [streaming, durationMs]);

  useEffect(() => {
    if (streaming) hasStreamed.current = true;
  }, [streaming]);

  // 自动收起：只对「本组件亲眼看着流式结束」的轮次触发一次。
  // 用户手动展开的历史轮次不该在一秒后被悄悄关掉。
  useEffect(() => {
    if (streaming || !open || hasAutoClosed.current || !hasStreamed.current) return;
    const timer = window.setTimeout(() => {
      hasAutoClosed.current = true;
      writeReasoningExpansion(turnId, false);
      setOpen(false);
    }, AUTO_CLOSE_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [streaming, open, turnId]);

  // 流式期间把内部滚动条钉在底部：思考是逐字追加的，用户要看的是最新一段。
  // 结束后不再强制滚动，让用户能停在任意位置回看。
  useEffect(() => {
    const node = contentRef.current;
    if (!node || !streaming) return;
    node.scrollTop = node.scrollHeight;
  }, [text, streaming]);

  // 空思考不占位：大多数非推理模型不会发 reasoning_delta。
  if (!text.trim()) return null;

  const title = streaming
    ? "思考中"
    : durationMs === null
      ? "思考过程"
      : `思考 ${formatSeconds(durationMs)} 秒`;

  const toggle = () => {
    setOpen((value) => {
      const next = !value;
      writeReasoningExpansion(turnId, next);
      return next;
    });
  };

  return (
    <div className="mt-2 rounded-sm border border-line bg-surface">
      <button
        type="button"
        aria-expanded={open}
        onClick={toggle}
        className="flex w-full items-center gap-1.5 rounded-sm px-2 py-1 text-left text-[11px] text-text-3 transition-colors hover:bg-surface-2 hover:text-text-2"
      >
        {/* 折展箭头：展开时旋转 180°，与正文的折叠卡保持一致。 */}
        <IconChevronDown className={`i-12 shrink-0 transition-transform ${open ? "rotate-180" : ""}`} />
        <span className="truncate">{title}</span>
        {streaming ? (
          // 流式中的呼吸点：提示模型还在想，不是界面卡住。
          <span className="size-1.5 shrink-0 animate-pulse rounded-full bg-primary" />
        ) : null}
        <span className="ml-auto shrink-0 tabular-nums">{text.length} 字</span>
      </button>
      {open ? (
        <div
          ref={contentRef}
          className="overflow-auto whitespace-pre-wrap break-words border-t border-line px-2.5 py-1.5 text-[11px] leading-relaxed text-text-3"
          style={{ maxHeight: CONTENT_MAX_HEIGHT_PX }}
        >
          {text}
        </div>
      ) : null}
    </div>
  );
}
