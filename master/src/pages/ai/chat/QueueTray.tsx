//! 排队指令托盘：贴在输入框上方，展示当前会话还没发出的指令。
//!
//! 队列本身存在会话里并已落盘，本组件只做展示与顺序编辑，
//! 不自己维护副本，避免界面和存储两头不一致。
//! 队列为空时整块不渲染，不占高度、不留空壳。

import { IconChevronDown, IconClose, IconList, IconTrash } from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import { useToast } from "../../../components/ui/toast";
import { clearQueue, moveQueued, removeQueued } from "../../../lib/aiChatStore";

/** 单条排队文本在界面上截断的长度；完整内容放进 title。 */
const PREVIEW_CHARS = 48;

/** 托盘入参。 */
export interface QueueTrayProps {
  /** 当前会话的排队指令；空数组时不渲染。 */
  queue: string[];
}

/** 把长指令压成一行预览，保留首部信息量最大的部分。 */
function preview(text: string): string {
  const singleLine = text.replace(/\s+/g, " ").trim();
  return singleLine.length > PREVIEW_CHARS ? `${singleLine.slice(0, PREVIEW_CHARS)}…` : singleLine;
}

/** 排队指令托盘。 */
export function QueueTray(props: QueueTrayProps) {
  const queue = props.queue;
  const toast = useToast();
  // 空队列直接消失：没有内容时任何边框和标题都是噪音。
  if (queue.length === 0) return null;

  return (
    <div className="border-t border-line bg-surface-2/60 px-4 py-2">
      <div className="mb-1 flex items-center gap-2">
        <IconList className="i-13 shrink-0 text-text-3" />
        <span className="text-[10.5px] font-semibold text-text-2">排队 {queue.length} 条</span>
        <span className="hidden text-[10px] text-text-3 sm:inline">当前任务结束后按顺序自动发送</span>
        <Button
          variant="ghost"
          size="sm"
          type="button"
          className="ml-auto"
          onClick={() => {
            clearQueue();
            toast("已清空排队指令", "info");
          }}
        >
          <IconClose className="i-12" />
          清空
        </Button>
      </div>

      <ol className="space-y-1">
        {queue.map((text, index) => (
          <li
            key={`${index}-${text.slice(0, 12)}`}
            className="flex items-center gap-1.5 rounded-sm bg-surface px-2 py-1"
          >
            <span className="w-4 shrink-0 text-right text-[10px] tabular-nums text-text-3">{index + 1}</span>
            <span className="min-w-0 flex-1 truncate text-[11.5px] text-text-2" title={text}>
              {preview(text)}
            </span>

            {/* 上移：第一条禁用，避免点了没反应。 */}
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              disabled={index === 0}
              onClick={() => moveQueued(index, index - 1)}
              aria-label="上移"
              title="上移"
            >
              <IconChevronDown className="i-12 rotate-180" />
            </Button>
            {/* 下移：最后一条禁用。 */}
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              disabled={index === queue.length - 1}
              onClick={() => moveQueued(index, index + 1)}
              aria-label="下移"
              title="下移"
            >
              <IconChevronDown className="i-12" />
            </Button>
            {/* 置顶：已经排第一时没有意义，直接禁用。 */}
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              disabled={index === 0}
              onClick={() => {
                moveQueued(index, 0);
                toast("已置顶，将在当前任务结束后执行", "info");
              }}
              aria-label="置顶"
              title="置顶"
            >
              <IconList className="i-12" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              type="button"
              onClick={() => removeQueued(index)}
              aria-label="删除这条排队指令"
              title="删除"
            >
              <IconTrash className="i-12" />
            </Button>
          </li>
        ))}
      </ol>
    </div>
  );
}
