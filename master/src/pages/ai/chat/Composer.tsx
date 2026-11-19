//! 底部输入区：草稿、Enter 发送、Shift+Enter 换行与停止按钮。
//!
//! 草稿写入模块仓库，切页或重启后仍在；发送与停止都委托给仓库动作。

import type { KeyboardEvent } from "react";
import { Textarea } from "../../../components/ui/textarea";
import { Button } from "../../../components/ui/button";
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
// 组件本身不判断能否发送：`canSend` 由父级根据供应商、模型、输入与运行状态算好，
// 这里只负责渲染与转发事件，按钮禁用逻辑因此只有一处。
// 同理，发送与停止都调用仓库动作，组件不直接碰 invoke。
export function ChatComposer(props: ChatComposerProps) {
  const { input, sending, stopping, running, canSend } = props;

  // Enter 发送、Shift+Enter 换行；是否真正发出由仓库再判定一次。
  // 只拦 Enter；Shift+Enter 交给 textarea 默认换行。
  // 真正能否发送仍由 sendAiInstruction 内部再判定一次。
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void sendAiInstruction();
    }
  };

  return (
    // 用 form 而不是 div：回车提交、可访问性提示与 type=submit 按钮
    // 都能直接复用原生行为，不需要额外挂全局键盘监听。
    // onSubmit 里 preventDefault，避免浏览器整页刷新。
    <form
      className="ai-chat-composer"
      onSubmit={(event) => {
        event.preventDefault();
        void sendAiInstruction();
      }}
    >
      {/* 受控 textarea：值来自仓库草稿，每次输入都写回仓库并持久化， */}
      {/* 因此切页、切会话都不会丢草稿。 */}
      <Textarea
        className="ai-chat-input"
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
      {/* 底栏左侧是快捷键提示，右侧是动作按钮； */}
      {/* 只有 run 进行中才渲染停止按钮，空闲时不出现无效控件。 */}
      <div className="ai-chat-composer-foot">
        <span className="ai-chat-hint">Enter 发送 · Shift+Enter 换行</span>
        <div className="ai-chat-composer-actions">
          {running ? (
            <Button variant="soft" type="button" onClick={() => void stopActiveAiRun()} disabled={stopping}>
              {/* 停止请求在途时按钮保持禁用并换文案，给出明确反馈。 */}
              {stopping ? "停止中…" : "停止"}
            </Button>
          ) : null}
          {/* 发送按钮跟随 canSend 禁用；发送在途时显示「发送中…」， */}
          {/* 防止重复提交产生两条并行指令。 */}
          <Button variant="primary" type="submit" disabled={!canSend}>
            {sending ? "发送中…" : "发送"}
          </Button>
        </div>
      </div>
    </form>
  );
}
