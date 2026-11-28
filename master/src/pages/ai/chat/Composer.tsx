//! 底部输入区：草稿、Enter 发送、斜杠命令与停止按钮。
//!
//! 草稿写入模块仓库，切页或重启后仍在；发送与停止都委托给仓库动作。
//! 组件不碰 invoke，也不自己判断「能不能发」——权限口径只保留在父级一处。
//! 供应商与模型 pill 在 ComposerToolbar 里，这里只管草稿与命令面板。

import { useState, type KeyboardEvent } from "react";
import { Textarea } from "../../../components/ui/textarea";
import { useToast } from "../../../components/ui/toast";
import {
  regenerateAiTurn,
  refreshAiStatus,
  sendAiInstruction,
  setAiChatInput,
  startNewAiConversation,
  stopActiveAiRun,
} from "../../../lib/aiChatStore";
import type { AttachedContextItem } from "../../../components/AiPanel/context.ts";
import type { AiProvider, UsageSummary } from "../../../lib/aiRunTypes";
import { AI_COMPOSER_INPUT_ID } from "./composerFocus.ts";
import { ContextMeter } from "./ContextMeter.tsx";
import { ComposerNotices } from "./ComposerNotices.tsx";
import { buildComposerNotices, type AiStatusInput } from "./composerNotices.ts";
import { ComposerToolbar } from "./ComposerToolbar.tsx";
import { commandQuery, matchCommands, type ChatCommand } from "./composerCommands.ts";
import { useComposerAutoSize } from "./useComposerAutoSize.ts";
import { openModelSettings } from "./openModelSettings.ts";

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
  /** 供应商目录；空数组表示 AI 设置还没配。 */
  providers: AiProvider[];
  /** 当前生效的供应商；null 表示无可用项。 */
  provider: AiProvider | null;
  /** 当前生效的模型；null 表示无可用项。 */
  model: string | null;
  /** 状态读取是否在途；读取期间禁用两个 pill，避免选到过期列表。 */
  statusLoading: boolean;
  /** 当前选中的上下文；随下一条指令发送，空数组或空 label 不会发出。 */
  attachedContext?: AttachedContextItem[];
  /** 最近一轮的预算与用量；缺失时输入区上方不显示占用条。 */
  usage?: UsageSummary;
  /** 最后一条轮次 id；`/retry` 用它重新执行原指令。 */
  lastTurnId?: string | null;
  /** 对话页算好的 AI 状态；配置问题在输入框上方提示，不再另设引导卡。 */
  aiStatus?: AiStatusInput;
}

/** 输入区本体。 */
// `canSend` 由父级根据供应商、模型、输入与运行状态算好，
// 这里只负责渲染与转发事件，按钮禁用逻辑因此只有一处。
export function ChatComposer(props: ChatComposerProps) {
  const { input, sending, stopping, running, canSend, providers, provider, model, statusLoading } = props;
  // 运行中发送不再被禁用，而是进队列；这里用轻提示告诉用户「已排队」，
  // 避免按了回车却看不到任何反应。
  const toast = useToast();

  // 斜杠命令面板的选中项与「用户刚按 Esc 关掉的那次查询」。
  // 记查询词而不是布尔值：草稿一变就要重新展开，不能一直藏着。
  const [commandIndex, setCommandIndex] = useState(0);
  const [dismissedQuery, setDismissedQuery] = useState<string | null>(null);

  // 输入框随内容长高；高度上限与最小行高都在 composerSize.ts 里定义。
  const { ref: composerRef } = useComposerAutoSize(input);

  const query = commandQuery(input);
  const commands = query !== null && query !== dismissedQuery ? matchCommands(query) : [];
  const activeIndex = commands.length === 0 ? 0 : Math.min(commandIndex, commands.length - 1);

  /** 统一提交入口：真正发出与入队都由仓库判定，界面只负责提示排队结果。 */
  const submit = async () => {
    const result = await sendAiInstruction(props.attachedContext);
    if (result === "queued") toast("当前任务执行中，已加入队列", "info");
  };

  /** 执行一条斜杠命令；命令本身不进入草稿，所以先清空输入。 */
  const executeCommand = (command: ChatCommand) => {
    setAiChatInput("");
    setDismissedQuery(null);
    setCommandIndex(0);
    switch (command.id) {
      case "new":
        startNewAiConversation();
        break;
      case "retry":
        // 没有历史时不留一个点了没反应的菜单项，直接给黄色提示。
        if (props.lastTurnId) void regenerateAiTurn(props.lastTurnId);
        else toast("还没有可重试的指令", "warn");
        break;
      case "settings":
        openModelSettings();
        break;
      case "stop":
        void stopActiveAiRun();
        break;
      case "clear":
        // 输入已在函数开头清空。
        break;
    }
  };

  /** Tab 把命令补成完整关键词，留给用户补参数或直接回车。 */
  const completeCommand = (command: ChatCommand) => {
    setAiChatInput(`/${command.keyword}`);
    setCommandIndex(0);
  };

  // Enter 发送、Shift+Enter 换行；面板打开时方向键 / Tab / Esc 先归面板。
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (commands.length > 0) {
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const delta = event.key === "ArrowDown" ? 1 : -1;
        setCommandIndex((activeIndex + delta + commands.length) % commands.length);
        return;
      }
      if (event.key === "Tab") {
        event.preventDefault();
        completeCommand(commands[activeIndex]);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setDismissedQuery(query);
        return;
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        executeCommand(commands[activeIndex]);
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void submit();
    }
  };

  return (
    // 用 form 而不是 div：回车提交与 type=submit 直接复用原生行为。
    // 顶部分隔线只在输入区承担，主区不再重复画一条。
    <div className="border-t border-line">
      <form
        className="mx-auto flex w-full max-w-[884px] flex-col gap-2 px-3 py-3"
        onSubmit={(event) => {
          event.preventDefault();
          void submit();
        }}
      >
        {/* 系统提示条放在占用条之上：上下文将满时先给一句人话和去向，
          而不是让用户自己去读进度条颜色。没有用量或未达阈值时整块不渲染。 */}
        <ComposerNotices
          notices={buildComposerNotices(props.usage, props.aiStatus)}
          onNewConversation={startNewAiConversation}
          onOpenSettings={openModelSettings}
          onRetry={() => void refreshAiStatus()}
          statusLoading={statusLoading}
        />

        {/* 用量条紧贴输入框上方：发送前能看到当前会话已吃掉多少上下文预算。 */}
        <ContextMeter usage={props.usage} />

        {/* 相对定位外壳：命令面板要贴在输入框正上方浮出，不挤压正文高度。 */}
        <div className="relative">
          {commands.length > 0 ? (
            <div
              className="absolute bottom-full left-0 z-20 mb-1 w-full max-w-[340px] overflow-hidden rounded-md border border-line bg-surface shadow-pop"
              role="listbox"
              aria-label="斜杠命令"
            >
              {commands.map((command, index) => (
                <button
                  key={command.id}
                  type="button"
                  role="option"
                  aria-selected={index === activeIndex}
                  // mousedown 先 preventDefault，点击面板时输入框不会丢焦点。
                  onMouseDown={(event) => event.preventDefault()}
                  onMouseEnter={() => setCommandIndex(index)}
                  onClick={() => executeCommand(command)}
                  className={`flex w-full items-baseline gap-2 px-2.5 py-1.5 text-left transition-colors ${
                    index === activeIndex ? "bg-accent-soft" : "hover:bg-surface-2"
                  }`}
                >
                  <span className="shrink-0 font-mono text-[11px] text-primary">/{command.keyword}</span>
                  <span className="min-w-0 flex-1 truncate text-[12px] text-text-2">{command.label}</span>
                  <span className="hidden max-w-[150px] shrink-0 truncate text-[11px] text-text-3 sm:block">
                    {command.hint}
                  </span>
                </button>
              ))}
            </div>
          ) : null}

          {/* 受控 textarea：值来自仓库草稿，每次输入都写回仓库并持久化，
            因此切页、切会话都不会丢草稿。
            高度由 useComposerAutoSize 写入：一行起步、随内容长高，
            到 200px 上限转为内部滚动。 */}
          <Textarea
            id={AI_COMPOSER_INPUT_ID}
            ref={composerRef}
            // 高度由钩子命令式写入：一行起步，超过上限转为内部滚动，不手动拖拽。
            className="min-h-0 resize-none text-[12.5px]"
            value={input}
            onChange={(event) => {
              // 草稿一变就重新允许命令面板，Esc 的关闭只对当次查询有效。
              setDismissedQuery(null);
              setCommandIndex(0);
              setAiChatInput(event.target.value);
            }}
            onKeyDown={handleKeyDown}
            // 运行中仍允许输入：用户可以先写下一条，等当前 run 结束再发送。
            placeholder={running ? "当前指令执行中，可先输入下一条，等结束后发送" : "用自然语言下达指令"}
            aria-label="AI 指令输入框"
          />
        </div>

        <ComposerToolbar
          providers={providers}
          provider={provider}
          model={model}
          statusLoading={statusLoading}
          running={running}
          stopping={stopping}
          sending={sending}
          canSend={canSend}
        />
      </form>
    </div>
  );
}
