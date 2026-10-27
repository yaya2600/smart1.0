// AI 对话面板：用自然语言下达指令，由 teamserver 自带的 AI 执行，这里只负责展示与确认。
//
// 状态不放在组件内：切到其他页面时 React Router 会卸载本组件，组件内的
// useState/useRef 会全部消失。聊天记录、输入草稿、会话 id 和后台轮询都由
// aiChatStore 持有并写入 localStorage，所以切页和重启程序后都能恢复。
//
// 安全边界：
// 1. 本页不执行任何工具，所有动作都在 teamserver 侧完成；
// 2. 唯一人工闸门是服务端返回 pending 时的确认弹窗，没有任何自动批准路径；
// 3. 轮询而不是 SSE：Tauri 的 api_get 只能取完整响应，run 事件按 seq 增量拉取；
// 4. 确认令牌不落盘，恢复历史后由 store 重新向服务端拉取 pending。
import { useEffect, useMemo, useRef, useSyncExternalStore } from "react";
import type { KeyboardEvent } from "react";
import { AiConfirmDialog } from "../components/AiConfirmDialog";
import { IconTerminal, IconWarning } from "../components/icons";
import { isTerminal, statusLabel, summarizeToolInput, toolResultText } from "../lib/aiRun";
import {
  confirmAiRunSnapshot,
  dismissAiPending,
  ensureAiChatStarted,
  getAiChatSnapshot,
  refreshAiStatus,
  sendAiInstruction,
  setAiChatInput,
  startNewAiConversation,
  stopActiveAiRun,
  subscribeAiChat,
} from "../lib/aiChatStore";

/** 本地时间显示：只到秒，避免消息头占宽。 */
function formatTime(ms: number): string {
  const date = new Date(ms);
  return Number.isNaN(date.getTime())
    ? "--:--:--"
    : date.toLocaleTimeString("zh-CN", { hour12: false });
}

/** AI 对话面板。 */
export function AiChat() {
  // 模块级 store：切页只取消界面订阅，不丢状态，也不会停掉后台轮询。
  const {
    turns,
    input,
    sending,
    stopping,
    aiInfo,
    statusError,
    statusLoading,
    dismissedToken,
  } = useSyncExternalStore(subscribeAiChat, getAiChatSnapshot, getAiChatSnapshot);

  // 消息流容器与「是否贴底」标记；纯视图状态，切页后重置无影响。
  const streamRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);

  // 首次挂载只初始化一次：读模型状态，并恢复上次未完成的 run。
  useEffect(() => {
    ensureAiChatStarted();
  }, []);

  // 当前仍在执行的轮次：同一时间只允许一轮，避免对话上下文交叉。
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && !isTerminal(turn.state.status)) ?? null,
    [turns],
  );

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
  const canSend =
    input.trim().length > 0 && !sending && activeTurn === null && !aiUnavailable;

  return (
    <section className="panel ai-chat-page" aria-label="AI 对话">
      <div className="panel-head">
        <div className="panel-title-group">
          <span className="panel-title">
            <IconTerminal className="i-14" /> AI 对话
          </span>
          <span className={aiUnavailable ? "ai-chat-model is-off" : "ai-chat-model"}>
            {statusLoading && aiInfo === null
              ? "读取模型…"
              : aiUnavailable
                ? "AI 未配置"
                : aiInfo?.model || "模型未命名"}
          </span>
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
            onClick={startNewAiConversation}
            disabled={activeTurn !== null || sending}
          >
            新会话
          </button>
        </div>
      </div>

      <div className="ai-chat-body">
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
              例如：列出所有在线 agent，汇总系统版本；或让 agent 执行一条命令。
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
              teamserver 的 profile 里没有可用的 Ai 配置（BaseUrl / Model / ApiKeyEnv）。
              修好后点「刷新状态」。
            </span>
          </div>
        ) : null}
        {statusError ? (
          <div className="ai-chat-banner is-warn" role="alert">
            <IconWarning className="i-14" />
            <span>读取 AI 状态失败：{statusError}</span>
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

      {showConfirm && pending && activeTurn?.runId ? (
        <AiConfirmDialog
          runId={activeTurn.runId}
          pending={pending}
          onClose={() => dismissAiPending(pending.token)}
          onConfirmed={confirmAiRunSnapshot}
        />
      ) : null}
    </section>
  );
}
