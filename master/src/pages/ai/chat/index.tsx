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
// 视图层只用到 React 自带钩子：useSyncExternalStore 直接订阅模块级仓库，
// 因此切页卸载再挂载时不会丢掉正在执行的轮次与输入草稿，
// 其余钩子只承担弹窗开关、滚动贴底这类纯视图状态。
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { AiConfirmDialog } from "../../../components/AiConfirmDialog";
import { AiDistillDialog } from "../../../components/AiDistillDialog";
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

/** AI 对话面板。 */
export function AiChat() {
  // 模块级仓库：切页只取消界面订阅，不丢状态，也不会停掉事件桥。
  // 订阅粒度是整个快照；仓库每次提交都返回新引用，React 据此决定重渲染，
  // 页面不可见时订阅随组件卸载解除，后台不会白白消耗渲染。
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

  // 蒸馏弹窗开关；弹窗自身持有候选与保存状态，关闭即丢弃。
  // 蒸馏弹窗只在打开时挂载，关闭即卸载并丢弃内部候选，
  // 避免把上一次的候选列表误当成新会话的结果。
  const [distillOpen, setDistillOpen] = useState(false);

  // 消息流容器与「是否贴底」标记；纯视图状态，切页后重置无影响。
  const streamRef = useRef<HTMLDivElement>(null);
  // 默认认为用户在看最新消息；一旦主动上翻就置 false，
  // 新 token 到达时不再强制抢滚动位置。
  const stickRef = useRef(true);

  // 首次挂载只初始化一次：建立事件桥，并读一次状态。
  useEffect(() => {
    // 初始化内部做两件事：挂上事件桥（幂等）、向运行时拉一次最新状态；
    // 重复调用是安全的，仓库用标志位保证只真正执行一次。
    // 这里不 await，首屏先渲染骨架，状态到达后自然刷新。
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

  // 判定口径是「有 runId 且状态未终结」，不看 sending 布尔值，
  // 这样刷新页面恢复历史后仍能准确识别后台还在跑的那一轮。
  // 当前仍在执行的轮次：每个会话只允许一轮，避免对话上下文交叉。
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && isLiveStatus(turn.state.status)) ?? null,
    [turns],
  );

  // 当前会话有效供应商与模型；profile 调整后自动回落到可用默认值。
  // 供应商列表为空时头部只显示占位，不会把 undefined 传进下拉框；
  // 解析失败回落默认值由 resolveProvider / resolveModel 负责。
  const providers = aiInfo?.providers ?? [];
  // 供应商与模型一一对应：换供应商后旧模型名会失效，由 resolveModel 兜底。
  const provider = resolveProvider(aiInfo, selectedProviderId);
  // 解析结果是「最终生效」组合，用户上次选择若已失效会自动回落到默认，
  // 发送时直接用这两个值，不再二次判断。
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
  // dismissedToken 记录用户点了「稍后」，同一令牌不再重复弹出。
  const pending = activeTurn?.state.pending ?? null;
  // 令牌相同说明用户已经关闭过这次确认，等下一次 pending 再弹。
  const showConfirm = pending !== null && pending.token !== dismissedToken;
  const aiUnavailable = aiInfo !== null && !aiInfo.available;
  const providerUnavailable = aiInfo !== null && provider !== null && !provider.available;
  // 发送条件是全部满足：有输入、没有发送中、没有执行中的轮次、
  // 运行时可用、供应商可用、模型已解析；任何一项不满足按钮就置灰，
  // 不把失败留到请求发出之后。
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
  // 只提示、不自动切换：切过去会打断用户当前的输入，
  // 所以做成横幅上的可点击入口，由用户决定何时处理。
  const otherPending = conversations.filter(
    (conversation) => conversation.id !== activeId && conversation.waitingConfirm,
  );

  // 渲染顺序固定：头部（会话/模型/操作）→ 布局（侧栏 + 消息流）→ 弹窗，
  // 弹窗放最后是为了让它叠在消息流之上，避免被滚动容器裁剪。
  return (
    <section className="panel ai-chat-page" aria-label="AI 对话">
      {/* 顶部栏只读快照：标题、供应商、模型、可用性都由仓库提供 */}
      {/* 刷新与蒸馏是显式动作，没有轮询后台任务 */}
      <ChatHeaderBar
        title={title}
        providers={providers}
        provider={provider}
        model={model}
        statusLoading={statusLoading}
        hasKnowledge={aiInfo?.knowledge === true}
        hasTurns={turns.length > 0}
        running={activeTurn !== null}
        onRefresh={() => void refreshAiStatus()}
        onDistill={() => setDistillOpen(true)}
        onNewConversation={startNewAiConversation}
      />

      <div className="ai-chat-layout">
        {/* 左侧会话列表：切换只改 activeId，不影响任何正在执行的轮次 */}
        <ConversationSidebar conversations={conversations} activeId={activeId} />

        <div className="ai-chat-main">
          {/* 横幅汇总需要用户知道的状态：其他会话待确认、运行时不可用、上次请求失败 */}
          {/* 全部为条件渲染，没有异常时整块不占高度 */}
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

          {/* 消息流本身不做虚拟滚动：单会话轮次有限，直接渲染更易保持锚点 */}
          <div
            className="ai-chat-stream"
            ref={streamRef}
            onScroll={(event) => {
              const element = event.currentTarget;
              // 用「剩余可滚动距离」判断贴底，避免不同缩放下阈值失真。
              stickRef.current =
                element.scrollHeight - element.scrollTop - element.clientHeight < STICK_TO_BOTTOM_PX;
            }}
          >
            {/* 空态只给引导语，不放快捷指令，避免误点触发真实工具调用 */}
            {turns.length === 0 ? (
              <div className="ai-chat-empty">
                <strong>用自然语言指挥运行时</strong>
                AI 运行在本机进程内，这里只负责发指令、看过程和确认危险动作。
                <br />
                {/* 上面两句是空态的全部文案，保持短句便于本地化替换 */}
                每个会话有独立的上下文与模型；左侧可随时切换，执行中的任务不会中断。
              </div>
            ) : (
              turns.map((turn) => (
                <TurnCard key={turn.id} turn={turn} activeId={activeId} resuming={resuming} />
              ))
            )}
          </div>

          {/* 输入区：发送与停止共用一个组件，按钮态由 canSend / running 推导 */}
          <ChatComposer
            input={input}
            sending={sending}
            stopping={stopping}
            running={activeTurn !== null}
            canSend={canSend}
          />
        </div>
      </div>

      {/* 确认弹窗需要 runId 才能回传结果，三者缺一就不渲染 */}
      {/* 关闭只做本地 dismiss，不向服务端发任何放弃信号 */}
      {showConfirm && pending && activeTurn?.runId ? (
        <AiConfirmDialog
          runId={activeTurn.runId}
          pending={pending}
          onClose={() => dismissAiPending(pending.token)}
          onResolved={confirmAiRunSnapshot}
        />
      ) : null}

      {/* 蒸馏弹窗依赖当前会话与模型，切换会话前先关闭可避免串味 */}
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
