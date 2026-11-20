//! 底部输入区：草稿、Enter 发送、Shift+Enter 换行与停止按钮。
//!
//! 草稿写入模块仓库，切页或重启后仍在；发送与停止都委托给仓库动作。
//! 组件不碰 invoke，也不自己判断「能不能发」——权限口径只保留在父级一处。

import type { KeyboardEvent } from "react";
import { Button } from "../../../components/ui/button";
import { Textarea } from "../../../components/ui/textarea";
import { sendAiInstruction, setAiChatInput, stopActiveAiRun } from "../../../lib/aiChatStore";

/** 输入区入参。 */
export interface ChatComposerProps {
  /** 当前会话草稿。 */
  input: string;
  /** 启动请求是否在途。 */
  sending: boolean;
  /** 停止请求是否在途。 */
  stopping: boolean;
  /** 当前是否有 run 正在执行。 */
  running: boolean;
  /** 当前是否允许发送；供应商、模型和输入都满足条件。 */
  canSend: boolean;
}

/** 输入区本体。 */
// `canSend` 由父级根据供应商、模型、输入与运行状态算好，
// 这里只负责渲染与转发事件，按钮禁用逻辑因此只有一处。
export function ChatComposer(props: ChatComposerProps) {
  const { input, sending, stopping, running, canSend } = props;

  // Enter 发送、Shift+Enter 换行；是否真正发出由仓库再判定一次。
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void sendAiInstruction();
    }
  };

  return (
    // 用 form 而不是 div：回车提交与 type=submit 直接复用原生行为。
    // 顶部分隔线只在输入区承担，主区不再重复画一条。
    <form
      className="flex flex-col gap-2 border-t border-line px-4 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        void sendAiInstruction();
      }}
    >
      {/* 受控 textarea：值来自仓库草稿，每次输入都写回仓库并持久化，
          因此切页、切会话都不会丢草稿。
          高度可手动拖拽，边界限制在 76–200px，避免占满整屏。 */}
      <Textarea
        className="max-h-[200px] min-h-[76px] resize-y text-[12.5px]"
        value={input}
        onChange={(event) => setAiChatInput(event.target.value)}
        onKeyDown={handleKeyDown}
        // 运行中仍允许输入：用户可以先写下一条，等当前 run 结束再发送。
        placeholder={
          running
            ? "当前指令执行中，可先输入下一条，等结束后发送"
            : "用自然语言下达指令，例如：列出所有在线 agent，汇总系统版本"
        }
        rows={3}
        aria-label="AI 指令输入框"
      />

      {/* 底栏：左快捷键提示、右动作按钮；只有 run 进行中才出现停止按钮。 */}
      <div className="flex items-center justify-between gap-2">
        <span className="text-[10.5px] text-text-3">Enter 发送 · Shift+Enter 换行</span>
        <div className="flex items-center gap-2">
          {running ? (
            <Button
              variant="soft"
              size="sm"
              type="button"
              onClick={() => void stopActiveAiRun()}
              disabled={stopping}
            >
              {/* 停止请求在途时保持禁用并换文案，给出明确反馈。 */}
              {stopping ? "停止中…" : "停止"}
            </Button>
          ) : null}
          {/* 发送按钮跟随 canSend 禁用；发送在途显示「发送中…」，
              防止重复提交产生两条并行指令。 */}
          <Button variant="primary" size="sm" type="submit" disabled={!canSend}>
            {sending ? "发送中…" : "发送"}
          </Button>
        </div>
      </div>
    </form>
  );
}
