// AI 对话面板：用自然语言下达指令，由 teamserver 自带的 AI 执行，这里只负责展示与确认。
//
// 状态不放在组件内：切到其他页面时 React Router 会卸载本组件，组件内的
// useState/useRef 会全部消失。会话列表、草稿、模型选择和后台轮询都由
// aiChatStore 持有并写入 localStorage，所以切页和重启程序后都能恢复。
//
// 安全边界：
// 1. 本页不执行任何工具，所有动作都在 teamserver 侧完成；
// 2. 唯一人工闸门是服务端返回 pending 时的确认弹窗，没有任何自动批准路径；
// 3. 轮询而不是 SSE：Tauri 的 api_get 只能取完整响应，run 事件按 seq 增量拉取；
// 4. 确认令牌不落盘，恢复历史后由 store 重新向服务端拉取 pending。
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { KeyboardEvent } from "react";
import { AiConfirmDialog } from "../components/AiConfirmDialog";
import { AiDistillDialog } from "../components/AiDistillDialog";
import { IconTerminal, IconWarning } from "../components/icons";
import {
  isTerminal,
  resolveModel,
  resolveProvider,
  statusLabel,
  summarizeToolInput,
  toolResultText,
} from "../lib/aiRun";
import {
  clearResyncNotice,
  confirmAiRunSnapshot,
  deleteAiConversation,
  dismissAiPending,
  ensureAiChatStarted,
  getAiChatSnapshot,
  refreshAiStatus,
  renameAiConversation,
  resumeSuspendedAiRun,
  sendAiInstruction,
  setAiChatInput,
  setConversationModel,
  setConversationProvider,
  startNewAiConversation,
  stopActiveAiRun,
  subscribeAiChat,
  switchAiConversation,
} from "../lib/aiChatStore";
import type { AiConversationSummary } from "../lib/aiChatStore";

/** 本地时间显示：只到秒，避免消息头占宽。 */
function formatTime(ms: number): string {
  const date = new Date(ms);
  return Number.isNaN(date.getTime())
    ? "--:--:--"
    : date.toLocaleTimeString("zh-CN", { hour12: false });
}

/** 会话列表的短时间：同一天只显示时分，跨天补上日期。 */
function formatConversationTime(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime()) || ms <= 0) return "刚刚";
  return date.toLocaleString("zh-CN", {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** 侧栏状态胶囊：优先显示需要操作的待确认，其次是执行中。 */
function conversationBadge(conversation: AiConversationSummary): {
  label: string;
  tone: string;
} | null {
  if (conversation.waitingConfirm) return { label: "待确认", tone: "is-waiting_confirm" };
  if (conversation.running) return { label: "执行中", tone: "is-running" };
  if (conversation.sending) return { label: "启动中", tone: "is-running" };
  if (conversation.status !== null) {
    return { label: statusLabel(conversation.status), tone: `is-${conversation.status}` };
  }
  return null;
}

/** AI 对话面板。 */
export function AiChat() {
  // 模块级 store：切页只取消界面订阅，不丢状态，也不会停掉后台轮询。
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
  } = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);

  // 蒸馏弹窗开关；弹窗自身持有候选与保存状态，关闭即丢弃。
  const [distillOpen, setDistillOpen] = useState(false);

  // 消息流容器与「是否贴底」标记；纯视图状态，切页后重置无影响。
  const streamRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);

  // 首次挂载只初始化一次：读模型状态，并恢复上次未完成的 run。
  useEffect(() => {
    ensureAiChatStarted();
  }, []);

  // 切换会话时回到最新消息；历史会话各自有独立滚动位置，这里只关心当前。
  useEffect(() => {
    stickRef.current = true;
    const element = streamRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [activeId]);

  // 当前仍在执行的轮次：每个会话只允许一轮，避免对话上下文交叉。
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && !isTerminal(turn.state.status)) ?? null,
    [turns],
  );

  // 当前会话有效供应商与模型；profile 调整后自动回落到可用默认值。
  const providers = aiInfo?.providers ?? [];
  const provider = resolveProvider(aiInfo, selectedProviderId);
  const model = resolveModel(provider, selectedModel);

  // 新内容到达时贴底滚动；用户主动上翻后不再打扰。
  useEffect(() => {
    const element = streamRef.current;
    if (element && stickRef.current) {
      element.scrollTop = element.scrollHeight;
    }
  }, [turns]);

  // Enter 发送、Shift+Enter 换行；发送中的判断交给 store。
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void sendAiInstruction();
    }
  };

  const pending = activeTurn?.state.pending ?? null;
  const showConfirm = pending !== null && pending.token !== dismissedToken;
  const aiUnavailable = aiInfo !== null && !aiInfo.available;
  const providerUnavailable = aiInfo !== null && provider !== null && !provider.available;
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
  const otherPending = conversations.filter(
    (conversation) => conversation.id !== activeId && conversation.waitingConfirm,
  );

  const handleDeleteConversation = (conversation: AiConversationSummary) => {
    if (conversation.running || conversation.sending) return;
    const confirmed = window.confirm(`删除会话「${conversation.title}」？聊天记录将无法恢复。`);
    if (confirmed) deleteAiConversation(conversation.id);
  };

  // 重命名只改标题，不影响会话内容与正在执行的任务；空标题由 store 忽略。
  const handleRenameConversation = (conversation: AiConversationSummary) => {
    const next = window.prompt("会话名称", conversation.title);
    if (next === null) return;
    const trimmed = next.trim();
    if (trimmed.length === 0 || trimmed === conversation.title) return;
    renameAiConversation(conversation.id, trimmed);
  };

  return (
    <section className="panel ai-chat-page" aria-label="AI 对话">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconTerminal className="i-14" /> AI 对话
          </span>
          <span className="ai-chat-current-title" title={title}>
            {title}
          </span>
          <div className="ai-chat-selects">
            <label className="ai-chat-select-field">
              <span>LLM</span>
              <select
                className="ai-chat-select"
                value={provider?.id ?? ""}
                onChange={(event) => setConversationProvider(event.target.value)}
                disabled={providers.length === 0 || statusLoading}
                aria-label="选择 LLM 供应商"
              >
                {providers.length === 0 ? <option value="">未配置</option> : null}
                {providers.map((item) => (
                  <option
                    key={item.id}
                    value={item.id}
                    disabled={!item.available && item.id !== provider?.id}
                  >
                    {item.label || item.id}
                    {item.available ? "" : "（缺少密钥）"}
                  </option>
                ))}
              </select>
            </label>
            <label className="ai-chat-select-field">
              <span>模型</span>
              <select
                className="ai-chat-select"
                value={model ?? ""}
                onChange={(event) => setConversationModel(event.target.value)}
                disabled={provider === null || !provider.available || provider.models.length === 0}
                aria-label="选择模型"
              >
                {provider === null || provider.models.length === 0 ? (
                  <option value="">无可用模型</option>
                ) : null}
                {provider?.models.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </div>
        <div className="panel-actions">
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => void refreshAiStatus()}
            disabled={statusLoading}
          >
            {statusLoading ? "读取中…" : "刷新状态"}
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={() => setDistillOpen(true)}
            disabled={turns.length === 0 || !aiInfo?.knowledge || activeTurn !== null}
            title={
              !aiInfo?.knowledge
                ? "teamserver 未绑定知识库"
                : activeTurn !== null
                  ? "当前指令执行中，结束后再蒸馏"
                  : undefined
            }
          >
            蒸馏本会话
          </button>
          <button type="button" className="btn btn-primary" onClick={startNewAiConversation}>
            新会话
          </button>
        </div>
      </div>

      <div className="ai-chat-layout">
        <aside className="ai-chat-sidebar" aria-label="会话列表">
          <div className="ai-chat-sidebar-head">
            <span>会话</span>
            <span className="ai-chat-sidebar-count">{conversations.length}</span>
          </div>
          <div className="ai-chat-conversation-list">
            {conversations.map((conversation) => {
              const badge = conversationBadge(conversation);
              const active = conversation.id === activeId;
              return (
                <div
                  className={active ? "ai-chat-conversation is-active" : "ai-chat-conversation"}
                  key={conversation.id}
                >
                  <button
                    type="button"
                    className="ai-chat-conversation-main"
                    onClick={() => switchAiConversation(conversation.id)}
                    title={conversation.title}
                  >
                    <span className="ai-chat-conversation-title">{conversation.title}</span>
                    <span className="ai-chat-conversation-meta">
                      <span>{formatConversationTime(conversation.updatedAtMs)}</span>
                      {badge ? (
                        <span className={`ai-chat-status ${badge.tone}`}>{badge.label}</span>
                      ) : null}
                    </span>
                  </button>
                  <button
                    type="button"
                    className="ai-chat-conversation-rename"
                    onClick={() => handleRenameConversation(conversation)}
                    title="重命名会话"
                    aria-label={`重命名会话 ${conversation.title}`}
                  >
                    ✎
                  </button>
                  <button
                    type="button"
                    className="ai-chat-conversation-delete"
                    onClick={() => handleDeleteConversation(conversation)}
                    disabled={conversation.running || conversation.sending}
                    title={
                      conversation.running || conversation.sending
                        ? "执行中的会话不能删除"
                        : "删除会话"
                    }
                    aria-label={`删除会话 ${conversation.title}`}
                  >
                    ×
                  </button>
                </div>
              );
            })}
          </div>
          <div className="ai-chat-sidebar-foot">模型选择只影响当前会话</div>
        </aside>

        <div className="ai-chat-main">
          {otherPending.length > 0 ? (
            <div className="ai-chat-banner is-warn" role="alert">
              <IconWarning className="i-14" />
              <span>{otherPending.length} 个其他会话正在等待确认。</span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => switchAiConversation(otherPending[0].id)}
              >
                切换过去
              </button>
            </div>
          ) : null}

          <div
            className="ai-chat-stream"
            ref={streamRef}
            onScroll={(event) => {
              const element = event.currentTarget;
              stickRef.current =
                element.scrollHeight - element.scrollTop - element.clientHeight < 80;
            }}
          >
            {turns.length === 0 ? (
              <div className="ai-chat-empty">
                <strong>用自然语言指挥 teamserver</strong>
                AI 运行在 teamserver 上，这里只负责发指令、看过程和确认危险动作。
                <br />
                每个会话有独立的上下文与模型；左侧可随时切换，执行中的任务不会中断。
              </div>
            ) : (
              turns.map((turn) => (
                <div className="ai-chat-turn" key={turn.id}>
                  <div className="ai-chat-row is-user">
                    <div className="ai-chat-bubble is-user">{turn.instruction}</div>
                  </div>
                  <div className="ai-chat-row">
                    <div className="ai-chat-bubble is-assistant">
                      <div className="ai-chat-bubble-head">
                        <span className={`ai-chat-status is-${turn.state.status}`}>
                          {statusLabel(turn.state.status)}
                        </span>
                        <span className="ai-chat-time">{formatTime(turn.startedAtMs)}</span>
                      </div>

                      {turn.state.tools.length > 0 ? (
                        <div className="ai-chat-tools">
                          {turn.state.tools.map((tool) => (
                            <details className="ai-chat-tool" key={tool.call_id}>
                              <summary>
                                <span className="ai-chat-tool-name">{tool.name || "工具"}</span>
                                <span className="ai-chat-tool-arg">
                                  {summarizeToolInput(tool.name, tool.input)}
                                </span>
                                <span
                                  className={
                                    tool.ok === null
                                      ? "ai-chat-tool-state"
                                      : tool.ok
                                        ? "ai-chat-tool-state is-ok"
                                        : "ai-chat-tool-state is-error"
                                  }
                                >
                                  {tool.ok === null ? "执行中" : tool.ok ? "成功" : "失败"}
                                </span>
                              </summary>
                              <pre>{toolResultText(tool.content ?? tool.input)}</pre>
                            </details>
                          ))}
                        </div>
                      ) : null}

                      {turn.state.text ? (
                        <p className="ai-chat-text">{turn.state.text}</p>
                      ) : turn.state.status === "running" ? (
                        <p className="ai-chat-thinking">AI 正在处理…</p>
                      ) : null}

                      {turn.state.error ? (
                        <p className="ai-chat-error" role="alert">
                          {turn.state.error}
                        </p>
                      ) : null}
                      {turn.transportError ? (
                        <p className="ai-chat-transport">
                          与 teamserver 的请求暂时失败，正在重试：{turn.transportError}
                        </p>
                      ) : null}

                      {/* 事件窗口过期只提示不阻塞；用户确认后清掉，避免每轮都刷屏。 */}
                      {turn.state.resyncNotice ? (
                        <div className="ai-chat-banner is-warn" role="status">
                          <IconWarning className="i-14" />
                          <span>{turn.state.resyncNotice}</span>
                          <button
                            type="button"
                            className="btn btn-soft"
                            onClick={() => clearResyncNotice(activeId, turn.id)}
                          >
                            知道了
                          </button>
                        </div>
                      ) : null}

                      {/* 挂起是 teamserver 重启后的中间态：只能恢复（新建 run）或取消。 */}
                      {turn.state.status === "suspended" && turn.runId !== null ? (
                        <div className="ai-chat-banner is-warn" role="status">
                          <span>
                            这次执行已挂起（teamserver 重启或中断）。恢复会新建一次 run，沿用原指令与会话，不重放旧工具调用。
                          </span>
                          <button
                            type="button"
                            className="btn btn-soft"
                            onClick={() => void resumeSuspendedAiRun()}
                            disabled={resuming}
                          >
                            {resuming ? "恢复中…" : "恢复执行"}
                          </button>
                        </div>
                      ) : null}
                    </div>
                  </div>
                </div>
              ))
            )}
          </div>

          {aiUnavailable ? (
            <div className="ai-chat-banner is-error" role="alert">
              <IconWarning className="i-14" />
              <span>
                teamserver 的 profile 里没有可用的 Ai 供应商（Providers 或旧版单供应商）。
                配好 ApiKeyEnv 后点「刷新状态」。
              </span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => void refreshAiStatus()}
                disabled={statusLoading}
              >
                {statusLoading ? "重试中…" : "重试"}
              </button>
            </div>
          ) : null}
          {providerUnavailable ? (
            <div className="ai-chat-banner is-warn" role="alert">
              <IconWarning className="i-14" />
              <span>当前供应商缺少 API key，请在顶部切换到其他可用供应商。</span>
            </div>
          ) : null}
          {statusError ? (
            <div className="ai-chat-banner is-warn" role="alert">
              <IconWarning className="i-14" />
              <span>读取 AI 状态失败：{statusError}</span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => void refreshAiStatus()}
                disabled={statusLoading}
              >
                {statusLoading ? "重试中…" : "重试"}
              </button>
            </div>
          ) : null}

          {/* 用户关掉了确认弹窗时保留一个入口，避免只能等超时 */}
          {pending !== null && !showConfirm ? (
            <div className="ai-chat-pending" role="alert">
              <IconWarning className="i-14" />
              <span>有一个危险动作仍在等待确认。</span>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => dismissAiPending(null)}
              >
                重新打开确认
              </button>
              <button
                type="button"
                className="btn btn-soft"
                onClick={() => void stopActiveAiRun()}
                disabled={stopping}
              >
                {stopping ? "取消中…" : "取消本次"}
              </button>
            </div>
          ) : null}

          <form
            className="ai-chat-composer"
            onSubmit={(event) => {
              event.preventDefault();
              void sendAiInstruction();
            }}
          >
            <textarea
              className="ai-chat-input"
              value={input}
              onChange={(event) => setAiChatInput(event.target.value)}
              onKeyDown={handleKeyDown}
              placeholder={
                activeTurn !== null
                  ? "当前指令执行中，可先输入下一条，等结束后发送"
                  : "用自然语言下达指令，例如：列出所有在线 agent，汇总系统版本"
              }
              rows={3}
              aria-label="AI 指令输入框"
            />
            <div className="ai-chat-composer-foot">
              <span className="ai-chat-hint">Enter 发送 · Shift+Enter 换行</span>
              <div className="ai-chat-composer-actions">
                {activeTurn !== null ? (
                  <button
                    type="button"
                    className="btn btn-soft"
                    onClick={() => void stopActiveAiRun()}
                    disabled={stopping}
                  >
                    {stopping ? "停止中…" : "停止"}
                  </button>
                ) : null}
                <button type="submit" className="btn btn-primary" disabled={!canSend}>
                  {sending ? "发送中…" : "发送"}
                </button>
              </div>
            </div>
          </form>
        </div>
      </div>

      {showConfirm && pending && activeTurn?.runId ? (
        <AiConfirmDialog
          runId={activeTurn.runId}
          pending={pending}
          onClose={() => dismissAiPending(pending.token)}
          onResolved={confirmAiRunSnapshot}
        />
      ) : null}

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
