//! 底部输入区：草稿、Enter 发送、停止按钮，以及 Codex 式的供应商/模型 pill。
//!
//! 草稿写入模块仓库，切页或重启后仍在；发送与停止都委托给仓库动作。
//! 组件不碰 invoke，也不自己判断「能不能发」——权限口径只保留在父级一处。
//! 供应商与模型选择从顶栏搬到这里：紧贴输入框，发送前一眼能看到当前组合。

import type { KeyboardEvent } from "react";
import { Button } from "../../../components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "../../../components/ui/select";
import { Textarea } from "../../../components/ui/textarea";
import { useToast } from "../../../components/ui/toast";
import {
  sendAiInstruction,
  setAiChatInput,
  setConversationModel,
  setConversationProvider,
  stopActiveAiRun,
} from "../../../lib/aiChatStore";
import type { AttachedContextItem } from "../../../components/AiPanel/ContextChips.tsx";
import type { AiProvider, UsageSummary } from "../../../lib/aiRunTypes";
import { AI_COMPOSER_INPUT_ID } from "./composerFocus.ts";
import { ContextMeter } from "./ContextMeter.tsx";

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
}

/** pill 触发按钮的公共外观：圆角胶囊、单行、比正文更小的字号。 */
// 用 tailwind-merge 覆盖 SelectTrigger 默认的 h-9 / w-full / 直角，
// 视觉上像 Codex 输入框底部的模型标签，而不是表单下拉框。
const PILL_TRIGGER_CLASS =
  "h-6 w-auto max-w-[170px] gap-1 rounded-full border-line bg-surface px-2.5 text-[11px] shadow-none";

/** 输入区本体。 */
// `canSend` 由父级根据供应商、模型、输入与运行状态算好，
// 这里只负责渲染与转发事件，按钮禁用逻辑因此只有一处。
export function ChatComposer(props: ChatComposerProps) {
  const { input, sending, stopping, running, canSend, providers, provider, model, statusLoading } = props;
  // 运行中发送不再被禁用，而是进队列；这里用轻提示告诉用户「已排队」，
  // 避免按了回车却看不到任何反应。
  const toast = useToast();

  /** 统一提交入口：真正发出与入队都由仓库判定，界面只负责提示排队结果。 */
  const submit = async () => {
    const result = await sendAiInstruction(props.attachedContext);
    if (result === "queued") toast("当前任务执行中，已加入队列", "info");
  };

  // Enter 发送、Shift+Enter 换行；是否真正发出由仓库再判定一次。
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void submit();
    }
  };

  return (
    // 用 form 而不是 div：回车提交与 type=submit 直接复用原生行为。
    // 顶部分隔线只在输入区承担，主区不再重复画一条。
    <form
      className="flex flex-col gap-2 border-t border-line px-4 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      {/* 用量条紧贴输入框上方：发送前能看到当前会话已吃掉多少上下文预算。 */}
      <ContextMeter usage={props.usage} />

      {/* 受控 textarea：值来自仓库草稿，每次输入都写回仓库并持久化，
          因此切页、切会话都不会丢草稿。
          高度可手动拖拽，边界限制在 76–200px，避免占满整屏。 */}
      <Textarea
        id={AI_COMPOSER_INPUT_ID}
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

      {/* 底栏：左模型选择与快捷键提示、右动作按钮；只有 run 进行中才出现停止按钮。 */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          {/* 供应商 pill：不可用项仍列出但禁用，避免用户以为它消失了。 */}
          <Select
            value={provider?.id ?? undefined}
            onValueChange={setConversationProvider}
            disabled={providers.length === 0 || statusLoading}
          >
            <SelectTrigger className={PILL_TRIGGER_CLASS} aria-label="选择 LLM 供应商">
              <SelectValue placeholder={providers.length === 0 ? "未配置供应商" : "选择供应商"} />
            </SelectTrigger>
            <SelectContent>
              {providers.map((item) => (
                <SelectItem
                  key={item.id}
                  value={item.id}
                  disabled={!item.available && item.id !== provider?.id}
                >
                  {item.label || item.id}
                  {item.available ? "" : "（缺少密钥）"}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>

          {/* 模型 pill：只列当前供应商声明的名字；供应商不可用时整体禁用。 */}
          <Select
            value={model ?? undefined}
            onValueChange={setConversationModel}
            disabled={provider === null || !provider.available || provider.models.length === 0}
          >
            <SelectTrigger className={PILL_TRIGGER_CLASS} aria-label="选择模型">
              <SelectValue placeholder="无可用模型" />
            </SelectTrigger>
            <SelectContent>
              {provider?.models.map((name) => (
                <SelectItem key={name} value={name}>
                  {name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>

          {/* 快捷键提示在窄屏隐藏，把宽度留给两个 pill。 */}
          <span className="hidden text-[10.5px] text-text-3 sm:inline">Enter 发送 · Shift+Enter 换行</span>
        </div>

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
            {sending ? "发送中…" : running ? "排队发送" : "发送"}
          </Button>
        </div>
      </div>
    </form>
  );
}
