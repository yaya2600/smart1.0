//! 单条消息的动作行：复制 / 重新生成 / 引用 / 编辑重发。
//!
//! 桌面端默认隐藏，悬停整条消息或键盘聚焦时才显形；窄屏强制显示，
//! 触屏用户不靠 hover 也能点到。所有动作都走仓库已有通道，
//! 组件本身不持有业务状态。
//!
//! 引用不新增上下文类别：把内容以 Markdown 引用块追加到草稿，
//! 用户能看见、能删掉，比塞进不可见的结构化字段更可控。

import type { ReactNode } from "react";
import { Copy, Pencil, Quote, RotateCcw } from "lucide-react";
import { Button } from "../../../components/ui/button";
import { useToast } from "../../../components/ui/toast";
import { appendAiChatInput, regenerateAiTurn, setAiChatInput } from "../../../lib/aiChatStore";
import { writeClipboardText } from "../../../lib/clipboard";
import { focusAiComposer } from "./composerFocus.ts";

/** 引用内容的上限；超出后截断，避免一条动作把草稿塞爆。 */
const QUOTE_MAX_CHARS = 1200;

/** 动作按钮的显隐规则：悬停整条消息显形，聚焦与窄屏常显。 */
const ACTION_CLASS =
  "opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100 max-lg:opacity-100";

/** 把正文转成 Markdown 引用块；每行都加 `> `，空行也保留。 */
function toQuoteBlock(text: string): string {
  const clipped = text.length > QUOTE_MAX_CHARS ? `${text.slice(0, QUOTE_MAX_CHARS)}…` : text;
  return clipped
    .split("\n")
    .map((line) => (line.length === 0 ? ">" : `> ${line}`))
    .join("\n");
}

/** 动作按钮：统一尺寸、提示与禁用态。 */
function ActionButton(props: {
  label: string;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      type="button"
      className={`${ACTION_CLASS} shrink-0`}
      onClick={props.onClick}
      title={props.label}
      aria-label={props.label}
      disabled={props.disabled}
    >
      {props.children}
    </Button>
  );
}

/** 一条消息的动作行。 */
export interface MessageActionsProps {
  /** 轮次 id；重新生成按它找回原始指令。 */
  turnId: string;
  /** 用户原始指令；编辑与重新生成都用它。 */
  instruction: string;
  /** 要复制 / 引用的文本；用户侧等于指令，助手侧等于正文。 */
  text: string;
  /** 消息归属：用户气泡只有复制与编辑，助手气泡有复制、重发与引用。 */
  role: "user" | "assistant";
  /** 该轮是否仍在执行；执行中禁用重新生成。 */
  busy: boolean;
}

/** 动作行本体。 */
export function MessageActions(props: MessageActionsProps) {
  const toast = useToast();
  const hasText = props.text.trim().length > 0;

  /** 复制当前文本；失败给红色提示，不静默吞错。 */
  const handleCopy = async () => {
    const copied = await writeClipboardText(props.text);
    toast(copied ? "已复制" : "复制失败：剪贴板不可用", copied ? "success" : "error");
  };

  /** 编辑重发：把原指令放回输入框，让用户改完再发。 */
  const handleEdit = () => {
    setAiChatInput(props.instruction);
    focusAiComposer();
    toast("已填入输入框，修改后发送", "success");
  };

  /** 引用：追加到草稿末尾，不覆盖用户正在写的内容。 */
  const handleQuote = () => {
    if (!hasText) return;
    appendAiChatInput(toQuoteBlock(props.text));
    focusAiComposer();
    toast("已引用到输入框", "success");
  };

  /** 重新生成：用同一指令新开一轮，旧回答留在历史里。 */
  const handleRegenerate = async () => {
    const started = await regenerateAiTurn(props.turnId);
    if (!started) {
      toast("当前有执行中的任务，稍后再试", "warn");
      return;
    }
    toast("已重新发起", "success");
  };

  return (
    <div className="flex items-center gap-0.5">
      {hasText ? (
        <ActionButton
          label={props.role === "user" ? "复制这条指令" : "复制这条回答"}
          onClick={() => void handleCopy()}
        >
          <Copy className="size-3.5" aria-hidden="true" />
        </ActionButton>
      ) : null}

      {props.role === "user" ? (
        <ActionButton label="编辑重发" onClick={handleEdit}>
          <Pencil className="size-3.5" aria-hidden="true" />
        </ActionButton>
      ) : (
        <>
          <ActionButton
            label={props.busy ? "执行中，暂不能重新生成" : "重新生成"}
            onClick={() => void handleRegenerate()}
            disabled={props.busy || props.instruction.trim().length === 0}
          >
            <RotateCcw className="size-3.5" aria-hidden="true" />
          </ActionButton>
          <ActionButton label="引用到输入框" onClick={handleQuote} disabled={!hasText}>
            <Quote className="size-3.5" aria-hidden="true" />
          </ActionButton>
        </>
      )}
    </div>
  );
}
