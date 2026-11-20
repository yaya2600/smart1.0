//! AI 对话面板：把指令发给同进程的 AI 运行时，并展示过程与确认。
//!
//! 状态不放在组件内：切到其他页面时 React Router 会卸载本组件，
//! useState/useRef 会全部消失。会话列表、草稿、模型选择和 run 状态
//! 都由 aiChatStore 持有并写入 localStorage，所以切页和重启后都能恢复。
//!
//! 安全边界：
//! 1. 本页不执行任何工具，所有动作都在 Rust 侧完成；
//! 2. 唯一人工闸门是服务端返回 pending 时的确认弹窗，没有自动批准路径；
//! 3. 用事件推送而不是轮询：`ai:token` 推进文本，`agent:event` 推进状态；
//! 4. 确认令牌不落盘，恢复历史后由仓库重新向服务端拉取 pending。
//!
//! 视图层只用到 React 自带钩子：useSyncExternalStore 直接订阅模块级仓库，
//! 因此切页卸载再挂载时不会丢掉正在执行的轮次与输入草稿，
//! 其余钩子只承担弹窗开关、滚动贴底这类纯视图状态。

import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { AiConfirmDialog } from "../../../components/AiConfirmDialog";
import { AiDistillDialog } from "../../../components/AiDistillDialog";
import { IconInfo, IconShield, IconTerminal } from "../../../components/icons";
import {
  confirmAiRunSnapshot,
  dismissAiPending,
  ensureAiChatStarted,
  getAiChatSnapshot,
  refreshAiStatus,
  startNewAiConversation,
  subscribeAiChat,
} from "../../../lib/aiChatStore";
import { isLiveStatus, resolveModel, resolveProvider } from "../../../lib/aiRun";
import { ChatBanners } from "./Banners.tsx";
import { ChatComposer } from "./Composer.tsx";
import { ConversationSidebar } from "./ConversationSidebar.tsx";
import { ChatHeaderBar } from "./HeaderBar.tsx";
import { TurnCard } from "./TurnCard.tsx";

/** 消息流距底部小于该值时视为「贴底」，单位像素。 */
const STICK_TO_BOTTOM_PX = 80;

/** 空态卡片上的三条说明：各自对应一个使用要点，保持短句便于本地化。 */
const EMPTY_HINTS = [
  {
    icon: IconTerminal,
    title: "在本机进程内运行",
    body: "AI 与 C2 业务同进程，不需要额外服务，也没有外部端口。",
  },
  {
    icon: IconInfo,
    title: "查资产、发指令、收结果",
    body: "自然语言描述目标，运行时会调用工具并把过程展示在这条会话里。",
  },
  {
    icon: IconShield,
    title: "危险动作必须确认",
    body: "会改动目标的操作都会弹确认框，没有自动批准路径。",
  },
] as const;

/** AI 对话面板。 */
export function AiChat() {
  // 模块级仓库：切页只取消界面订阅，不丢状态，也不会停掉事件桥。
  // 订阅粒度是整个快照；仓库每次提交都返回新引用，React 据此决定重渲染。
  // 第三个参数是服务端快照占位，本页没有 SSR，直接复用同一个读取函数。
  const snapshot = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);
  const {
    conversations,
    activeId,
    sessionId,
    title,
    turns,
    input,
    sending,
    stopping,
    resuming,
    provider: selectedProviderId,
    model: selectedModel,
    aiInfo,
    statusError,
    statusLoading,
    dismissedToken,
  } = snapshot;

  // 蒸馏弹窗开关；弹窗只在打开时挂载，关闭即卸载并丢弃内部候选。
  const [distillOpen, setDistillOpen] = useState(false);

  // 窄屏会话抽屉开关。宽屏（>= lg）侧栏常驻，该状态不参与渲染。
  const [sidebarOpen, setSidebarOpen] = useState(false);

  // 消息流容器与「是否贴底」标记；纯视图状态，切页后重置无影响。
  const streamRef = useRef<HTMLDivElement>(null);
  // 默认认为用户在看最新消息；一旦主动上翻就置 false，
  // 新 token 到达时不再强制抢滚动位置。
  const stickRef = useRef(true);

  // 首次挂载只初始化一次：建立事件桥，并读一次状态。
  // 初始化是幂等的，重复调用不会重复挂桥；这里不 await，首屏先渲染骨架。
  useEffect(() => {
    ensureAiChatStarted();
  }, []);

  // 切换会话时回到最新消息；历史会话各自有独立滚动位置，这里只关心当前。
  useEffect(() => {
    // 换会话等同「重新看最新」，先把贴底标记复位，
    // 再去改滚动位置，顺序反过来会被后续滚动事件覆盖。
    stickRef.current = true;
    const element = streamRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [activeId]);

  // 抽屉只负责「挑会话」：选中后立即收起，避免遮罩继续挡住消息流。
  // 宽屏下抽屉根本不渲染，这里置 false 没有副作用。
  useEffect(() => {
    setSidebarOpen(false);
  }, [activeId]);

  // 视口跨过 lg 断点时收起抽屉：宽屏本来就常驻侧栏，
  // 再缩回窄屏时不应该自动弹出上次遗留的抽屉。断点与 Tailwind 的 lg 一致。
  useEffect(() => {
    const media = window.matchMedia("(min-width: 1024px)");
    const handleChange = () => {
      if (media.matches) setSidebarOpen(false);
    };
    media.addEventListener("change", handleChange);
    return () => media.removeEventListener("change", handleChange);
  }, []);

  // Esc 关闭抽屉：只在打开时挂监听，关闭即卸载，不做常驻全局监听。
  useEffect(() => {
    if (!sidebarOpen) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setSidebarOpen(false);
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [sidebarOpen]);

  // 判定口径是「有 runId 且状态未终结」，不看 sending 布尔值，
  // 这样刷新页面恢复历史后仍能准确识别后台还在跑的那一轮。
  // 当前仍在执行的轮次：每个会话只允许一轮，避免对话上下文交叉。
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && isLiveStatus(turn.state.status)) ?? null,
    [turns],
  );

  // 当前会话有效供应商与模型；profile 调整后自动回落到可用默认值。
  // 供应商列表为空时头部只显示占位，不会把 undefined 传进下拉框。
  const providers = aiInfo?.providers ?? [];
  // 供应商与模型一一对应：换供应商后旧模型名会失效，由 resolveModel 兜底。
  const provider = resolveProvider(aiInfo, selectedProviderId);
  // 解析结果是「最终生效」组合，用户上次选择若已失效会自动回落到默认。
  const model = resolveModel(provider, selectedModel);

  // 新内容到达时贴底滚动；用户主动上翻后不再打扰。
  useEffect(() => {
    const element = streamRef.current;
    if (element && stickRef.current) {
      element.scrollTop = element.scrollHeight;
    }
  }, [turns]);

  // 待确认动作挂在轮次状态里，只有服务端明确返回 pending 才出现，
  // 前端不会自行推断危险动作，闸门完全在运行时一侧。
  const pending = activeTurn?.state.pending ?? null;
  // 令牌相同说明用户已经关闭过这次确认，等下一次 pending 再弹。
  const showConfirm = pending !== null && pending.token !== dismissedToken;
  const aiUnavailable = aiInfo !== null && !aiInfo.available;
  const providerUnavailable = aiInfo !== null && provider !== null && !provider.available;

  // 发送条件是全部满足：有输入、没有发送中、没有执行中的轮次、
  // 运行时可用、供应商可用、模型已解析；任何一项不满足按钮就置灰。
  const canSend =
    input.trim().length > 0 &&
    !sending &&
    activeTurn === null &&
    aiInfo !== null &&
    aiInfo.available &&
    provider !== null &&
    provider.available &&
    model !== null;

  // 其他会话有待确认动作时给一个跳转入口，避免只看见当前会话。
  // 只提示、不自动切换：切过去会打断用户当前的输入。
  const otherPending = conversations.filter(
    (conversation) => conversation.id !== activeId && conversation.waitingConfirm,
  );

  // 渲染顺序固定：头部 → 布局（侧栏 + 主区）→ 弹窗；
  // 弹窗放最后是为了让它叠在消息流之上，避免被滚动容器裁剪。
  return (
    // .panel 自带圆角描边、纵向 flex 与 overflow:hidden，
    // 这里不再重复写尺寸与背景，避免两套表面样式打架。
    <section className="panel" aria-label="AI 对话">
      {/* 顶部栏只读快照：标题、供应商、模型、可用性都由仓库提供。 */}
      <ChatHeaderBar
        title={title}
        statusLoading={statusLoading}
        hasKnowledge={aiInfo?.knowledge === true}
        hasTurns={turns.length > 0}
        running={activeTurn !== null}
        sidebarOpen={sidebarOpen}
        onToggleSidebar={() => setSidebarOpen((open) => !open)}
        onRefresh={() => void refreshAiStatus()}
        onDistill={() => setDistillOpen(true)}
        onNewConversation={startNewAiConversation}
      />

      {/* 主体左右分栏：侧栏固定 220px，主区占满剩余宽度。
          min-h-0 是滚动容器的前提，缺了它子元素会把面板撑高。 */}
      <div className="flex min-h-0 flex-1">
        {/* 左侧会话列表：切换只改 activeId，不影响任何正在执行的轮次。
            窄屏（< lg）隐藏，改由下面的抽屉承载；断点与顶栏开关保持一致。 */}
        <ConversationSidebar conversations={conversations} activeId={activeId} className="hidden lg:flex" />

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          {/* 横幅汇总需要用户知道的状态；没有异常时整块不占高度。 */}
          <ChatBanners
            otherPending={otherPending}
            aiUnavailable={aiUnavailable}
            providerUnavailable={providerUnavailable}
            statusError={statusError}
            statusLoading={statusLoading}
            hasPending={pending !== null}
            showConfirm={showConfirm}
            stopping={stopping}
            onRefresh={() => void refreshAiStatus()}
          />

          {/* 消息流本身不做虚拟滚动：单会话轮次有限，直接渲染更易保持锚点。 */}
          <div
            className="min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4"
            ref={streamRef}
            onScroll={(event) => {
              const element = event.currentTarget;
              // 用「剩余可滚动距离」判断贴底，避免不同缩放下阈值失真。
              stickRef.current =
                element.scrollHeight - element.scrollTop - element.clientHeight < STICK_TO_BOTTOM_PX;
            }}
          >
            {/* 空态只给引导卡片，不放快捷指令，避免误点触发真实工具调用。 */}
            {turns.length === 0 ? (
              <div className="mx-auto flex max-w-[520px] flex-col gap-4 py-10">
                <div className="text-center">
                  <div className="text-[13px] font-semibold text-text">用自然语言指挥运行时</div>
                  <div className="mt-1 text-[11.5px] text-text-3">
                    每个会话有独立的上下文与模型，执行中的任务不会因为切换会话而中断。
                  </div>
                </div>
                {/* 三条说明分别对应运行位置、能力范围与安全闸门。 */}
                <div className="grid gap-2">
                  {EMPTY_HINTS.map((item) => {
                    const Icon = item.icon;
                    return (
                      <div
                        key={item.title}
                        className="flex items-start gap-3 rounded-md border border-line bg-surface-2 px-3 py-2.5"
                      >
                        <Icon className="i-14 mt-0.5 shrink-0 text-primary" />
                        <div className="min-w-0">
                          <div className="text-[11.5px] font-semibold text-text-2">{item.title}</div>
                          <div className="mt-0.5 text-[11px] leading-relaxed text-text-3">{item.body}</div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ) : (
              turns.map((turn) => (
                <TurnCard key={turn.id} turn={turn} activeId={activeId} resuming={resuming} />
              ))
            )}
          </div>

          {/* 输入区：发送与停止共用一个组件，按钮态由 canSend / running 推导。 */}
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
          />
        </div>
      </div>

      {/* 窄屏会话抽屉：只在 < lg 且用户主动打开时渲染。
          遮罩点击与 Esc 都收起；点会话由 onAfterSwitch 收起。
          不做 focus trap —— 抽屉里没有必须完成的表单，保持轻量。 */}
      {sidebarOpen ? (
        <div className="fixed inset-0 z-40 lg:hidden" role="dialog" aria-modal="true" aria-label="会话列表">
          <div
            className="absolute inset-0 bg-[rgba(13,27,47,.32)]"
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

      {/* 确认弹窗需要 runId 才能回传结果，三者缺一就不渲染。
          关闭只做本地 dismiss，不向服务端发任何放弃信号。 */}
      {showConfirm && pending && activeTurn?.runId ? (
        <AiConfirmDialog
          runId={activeTurn.runId}
          pending={pending}
          onClose={() => dismissAiPending(pending.token)}
          onResolved={confirmAiRunSnapshot}
        />
      ) : null}

      {/* 蒸馏弹窗依赖当前会话与模型，切换会话前先关闭可避免串味。 */}
      {distillOpen ? (
        <AiDistillDialog
          sessionId={sessionId}
          provider={provider?.id ?? null}
          model={model}
          onClose={() => setDistillOpen(false)}
        />
      ) : null}
    </section>
  );
}
