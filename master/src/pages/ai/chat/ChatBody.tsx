//! 对话主体：面板嵌入态与整页态共用同一套逻辑。
//!
//! 差异只有外壳：
//! - 整页态（AiChat）保留 ChatHeaderBar 与常驻侧栏；
//! - 嵌入态（右侧面板）去掉页级 header/footer，改用紧凑工具条，
//!   侧栏收进抽屉，标题由面板 Dock 承担。
//!
//! 状态不放在组件内：会话列表、草稿、模型选择和 run 状态都由
//! aiChatStore 持有并持久化，所以切页、收起面板、重启后都能恢复。
//!
//! 安全边界：
//! 1. 本组件不执行任何工具，所有动作都在 Rust 侧完成；
//! 2. 只用事件推送，不轮询、不 fetch / XHR / WebSocket；
//! 3. attachedContext 随启动请求发送到后端 ai_run；组件不自行拼请求字段。

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { AiDistillDialog } from "../../../components/AiDistillDialog";
import {
  IconChevronDown,
  IconClose,
  IconMenu,
  IconPlus,
  IconRefresh,
  IconSparkle,
} from "../../../components/icons";
import { Button } from "../../../components/ui/button";
import {
  ensureAiChatStarted,
  getAiChatSnapshot,
  refreshAiStatus,
  startNewAiConversation,
  subscribeAiChat,
} from "../../../lib/aiChatStore";
import { isLiveStatus, resolveModel, resolveProvider } from "../../../lib/aiRun";
import { AI_CONTEXT_KIND_LABELS, type AttachedContextItem } from "../../../components/AiPanel/context.ts";
import { ChatComposer } from "./Composer.tsx";
import { QueueTray } from "./QueueTray.tsx";
import { EmptyChat } from "./EmptyChat.tsx";
import { ConversationSidebar } from "./ConversationSidebar.tsx";
import { ChatHeaderBar } from "./HeaderBar.tsx";
import { TurnCard } from "./TurnCard.tsx";
import { UsageHeader } from "./UsageHeader.tsx";
import { useStickToBottom } from "./useStickToBottom.ts";

/** 对话主体入参。 */
export interface ChatBodyProps {
  /** 面板选中的上下文；随下一条指令发送到运行层。 */
  attachedContext?: AttachedContextItem[];
  /** 是否为右侧面板嵌入态。 */
  embedded?: boolean;
  /** 是否在宽屏常驻会话侧栏（整页态使用）。 */
  showSidebar?: boolean;
}

/** 对话主体。 */
export function ChatBody(props: ChatBodyProps) {
  const embedded = props.embedded === true;
  const attachedContext = props.attachedContext ?? [];

  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);
  const {
    conversations,
    activeId,
    sessionId,
    title,
    turns,
    input,
    queue,
    sending,
    stopping,
    resuming,
    provider: selectedProviderId,
    model: selectedModel,
    aiInfo,
    statusError,
    statusLoading,
  } = snapshot;

  const [distillOpen, setDistillOpen] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(false);

  // 滚动锚定：贴底跟随、上翻不打扰、切换会话回底。
  const { containerRef, contentRef, handleScroll, scrollToBottom, showJumpToBottom, unseenCount } =
    useStickToBottom(activeId, turns.length);

  // 首次挂载初始化事件桥；幂等，重复调用安全。
  useEffect(() => {
    ensureAiChatStarted();
  }, []);

  // 选中会话后收起抽屉。
  useEffect(() => {
    setSidebarOpen(false);
  }, [activeId]);

  // 跨过 lg 断点时收起抽屉，避免窄屏遗留状态弹回。
  useEffect(() => {
    const media = window.matchMedia("(min-width: 1024px)");
    const handleChange = () => {
      if (media.matches) setSidebarOpen(false);
    };
    media.addEventListener("change", handleChange);
    return () => media.removeEventListener("change", handleChange);
  }, []);

  // Esc 关闭抽屉；只在打开时挂监听。
  useEffect(() => {
    if (!sidebarOpen) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setSidebarOpen(false);
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [sidebarOpen]);

  // 每个会话只允许一轮执行；用 runId + 状态判定，刷新页面后仍准确。
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && isLiveStatus(turn.state.status)) ?? null,
    [turns],
  );

  // 用量条取「最后一条轮次」的摘要：正在跑的轮次还没有 usage，
  // 此时继续显示上一轮结果，比整条消失更稳定。
  const latestUsage = turns.length > 0 ? turns[turns.length - 1]?.state.usage : undefined;

  const providers = aiInfo?.providers ?? [];
  const provider = resolveProvider(aiInfo, selectedProviderId);
  const model = resolveModel(provider, selectedModel);

  const aiUnavailable = aiInfo !== null && !aiInfo.available;
  const providerUnavailable = aiInfo !== null && provider !== null && !provider.available;
  const canSend =
    input.trim().length > 0 &&
    !sending &&
    aiInfo !== null &&
    aiInfo.available &&
    provider !== null &&
    provider.available &&
    model !== null;

  // 蒸馏需要三件事同时成立：知识库已绑定、没有 run 在执行、会话里有消息。
  const distillDisabled = !aiInfo?.knowledge || activeTurn !== null || turns.length === 0;

  const handleRefresh = () => void refreshAiStatus();
  const handleDistill = () => setDistillOpen(true);
  const handleNewConversation = startNewAiConversation;

  return (
    <div
      className={
        embedded ? "relative flex min-h-0 min-w-0 flex-1 flex-col" : "flex min-h-0 min-w-0 flex-1 flex-col"
      }
    >
      {embedded ? (
        // 嵌入态工具条：标题由面板 Dock 承担，这里只放会话级动作。
        <div className="ai-chat-toolbar">
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            onClick={() => setSidebarOpen(true)}
            aria-label="打开会话列表"
            title="会话列表"
          >
            <IconMenu className="i-14" />
          </Button>
          <span className="min-w-0 flex-1 truncate text-[11px] font-semibold text-text-2" title={title}>
            {title}
          </span>
          {/* 240px 下文字按钮会把标题挤没：同步 / 提炼 / 新会话一律收成图标按钮，标题独占剩余宽度。 */}
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            onClick={handleRefresh}
            disabled={statusLoading}
            aria-label="同步状态"
            title={statusLoading ? "读取中…" : "同步状态"}
          >
            <IconRefresh className="i-14" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            type="button"
            onClick={handleDistill}
            disabled={distillDisabled}
            aria-label="提炼到知识库"
            title={
              !aiInfo?.knowledge
                ? "未绑定知识库"
                : activeTurn !== null
                  ? "当前指令执行中"
                  : turns.length === 0
                    ? "会话还没有消息"
                    : "提炼到知识库"
            }
          >
            <IconSparkle className="i-14" />
          </Button>
          <Button
            variant="primary"
            size="icon-sm"
            type="button"
            onClick={handleNewConversation}
            aria-label="新会话"
            title="新会话"
          >
            <IconPlus className="i-14" />
          </Button>
        </div>
      ) : (
        <ChatHeaderBar
          title={title}
          statusLoading={statusLoading}
          hasKnowledge={aiInfo?.knowledge === true}
          hasTurns={turns.length > 0}
          running={activeTurn !== null}
          sidebarOpen={sidebarOpen}
          onToggleSidebar={() => setSidebarOpen((open) => !open)}
          onRefresh={handleRefresh}
          onDistill={handleDistill}
          onNewConversation={handleNewConversation}
        />
      )}

      <div className="flex min-h-0 flex-1">
        {props.showSidebar === true ? (
          <ConversationSidebar conversations={conversations} activeId={activeId} className="hidden lg:flex" />
        ) : null}

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <UsageHeader turns={turns} />

          <div className="relative flex min-h-0 flex-1 flex-col">
            <div
              className="min-h-0 flex-1 overflow-y-auto px-3 py-3"
              ref={containerRef}
              onScroll={handleScroll}
            >
              <div className="mx-auto w-full max-w-[860px] space-y-3" ref={contentRef}>
                {turns.length === 0 ? (
                  <EmptyChat />
                ) : (
                  turns.map((turn) => (
                    <TurnCard key={turn.id} turn={turn} activeId={activeId} resuming={resuming} />
                  ))
                )}
              </div>
            </div>
            {showJumpToBottom ? (
              <Button
                variant="soft"
                size="sm"
                type="button"
                className="absolute bottom-3 left-1/2 -translate-x-1/2 shadow-pop"
                onClick={scrollToBottom}
              >
                <IconChevronDown className="i-14" />
                {unseenCount > 0 ? `${unseenCount} 条新内容` : "回到底部"}
              </Button>
            ) : null}
          </div>

          {/* 面板选中的上下文：随下一条指令一并发送。 */}
          {attachedContext.length > 0 ? (
            <div className="mx-auto w-full max-w-[884px] px-3 pb-2">
              <div className="ai-attached-bar">
                <span className="ai-attached-title">上下文</span>
                {attachedContext.map((item) => (
                  <span className="ai-attached-chip" key={item.kind}>
                    {AI_CONTEXT_KIND_LABELS[item.kind]}：{item.label}
                    {/* 面板顶部那条常驻来源条已去掉，清除入口收在这里：
                        与来源页共用同一个 window 事件，label 为空串即移除。 */}
                    <button
                      type="button"
                      className="ai-attached-x"
                      aria-label={`移除${AI_CONTEXT_KIND_LABELS[item.kind]}`}
                      onClick={() =>
                        window.dispatchEvent(
                          new CustomEvent("smartlink:ai-context", { detail: { kind: item.kind, label: "" } }),
                        )
                      }
                    >
                      <IconClose className="i-12" />
                    </button>
                  </span>
                ))}
              </div>
            </div>
          ) : null}

          <QueueTray queue={queue} />

          <ChatComposer
            input={input}
            sending={sending}
            stopping={stopping}
            running={activeTurn !== null}
            canSend={canSend}
            providers={providers}
            provider={provider}
            model={model}
            statusLoading={statusLoading}
            attachedContext={attachedContext}
            usage={latestUsage}
            lastTurnId={turns.length > 0 ? turns[turns.length - 1].id : null}
            aiStatus={{ aiUnavailable, providerUnavailable, statusError }}
          />
        </div>
      </div>

      {sidebarOpen ? (
        <div
          className={embedded ? "absolute inset-0 z-40" : "fixed inset-0 z-40 lg:hidden"}
          role="dialog"
          aria-modal="true"
          aria-label="会话列表"
        >
          <div
            className="absolute inset-0 bg-[var(--scrim-chat)]"
            onClick={() => setSidebarOpen(false)}
            aria-hidden="true"
          />
          <ConversationSidebar
            conversations={conversations}
            activeId={activeId}
            className="absolute inset-y-0 left-0 z-50 w-[280px] max-w-[85vw] border-r border-line bg-surface-2 shadow-pop"
            onAfterSwitch={() => setSidebarOpen(false)}
            onClose={() => setSidebarOpen(false)}
          />
        </div>
      ) : null}

      {distillOpen ? (
        <AiDistillDialog
          sessionId={sessionId}
          provider={provider?.id ?? null}
          model={model}
          onClose={() => setDistillOpen(false)}
        />
      ) : null}
    </div>
  );
}
