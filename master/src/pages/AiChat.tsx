// AI 对话面板：用自然语言下达指令，由 teamserver 自带的 AI 执行，这里只负责展示与确认。
//
// 安全边界：
// 1. 本页不执行任何工具，所有动作都在 teamserver 侧完成；
// 2. 唯一人工闸门是服务端返回 pending 时的确认弹窗，没有任何自动批准路径；
// 3. 轮询而不是 SSE：Tauri 的 api_get 只能取完整响应，run 事件按 seq 增量拉取。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { KeyboardEvent } from "react";
import { AiConfirmDialog } from "../components/AiConfirmDialog";
import { IconTerminal, IconWarning } from "../components/icons";
import {
  EMPTY_RUN_STATE,
  POLL_INTERVAL_MS,
  applySnapshot,
  cancelAiRun,
  getAiRun,
  getAiStatus,
  isTerminal,
  startAiRun,
  statusLabel,
  summarizeToolInput,
  toolResultText,
} from "../lib/aiRun";
import type { AiStatus, ChatRunState, RunSnapshot } from "../lib/aiRunTypes";
import { httpStatusMessage, parseHttpError } from "../lib/apiError";

/** 一轮对话在前端的完整状态：用户指令 + 服务端 run 快照。 */
interface ChatTurn {
  /** 前端本地 id；轮询和确认都用它定位这一轮。 */
  id: string;
  /** 服务端 run id；启动失败时为 null。 */
  runId: string | null;
  /** 用户原始指令。 */
  instruction: string;
  /** 本地开始时间（Unix 毫秒），只用于界面显示。 */
  startedAtMs: number;
  /** 事件累积出的可渲染状态。 */
  state: ChatRunState;
  /** 轮询/取消等请求失败原因，与 run 自身的 error 分开。 */
  transportError: string | null;
}

/** 把任意异常还原成可读中文。 */
function describeError(caught: unknown): string {
  const detail = parseHttpError(caught);
  const statusHint = httpStatusMessage(detail.status);
  if (statusHint) return `${statusHint}（${detail.message}）`;
  if (detail.code) return `${detail.code}：${detail.message}`;
  return detail.message || "请求失败，请重试";
}

/** 本地时间显示：只到秒，避免消息头占宽。 */
function formatTime(ms: number): string {
  const date = new Date(ms);
  return Number.isNaN(date.getTime())
    ? "--:--:--"
    : date.toLocaleTimeString("zh-CN", { hour12: false });
}

/** 生成会话 id；非安全上下文没有 randomUUID 时退回时间戳加随机数。 */
function newSessionId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `session-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

/** 新建一轮空白状态；tools 单独给数组，避免多个 turn 共享同一引用。 */
function emptyState(): ChatRunState {
  return { ...EMPTY_RUN_STATE, tools: [] };
}

/** AI 对话面板。 */
export function AiChat() {
  // 已完成的对话轮次
  const [turns, setTurns] = useState<ChatTurn[]>([]);
  // 输入框内容
  const [input, setInput] = useState("");
  // 启动请求进行中
  const [sending, setSending] = useState(false);
  // 停止请求进行中
  const [stopping, setStopping] = useState(false);
  // teamserver AI 可用性
  const [aiInfo, setAiInfo] = useState<AiStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [statusLoading, setStatusLoading] = useState(true);
  // 被用户临时关闭的确认令牌：同一令牌不再自动弹出，可手动重新打开
  const [dismissedToken, setDismissedToken] = useState<string | null>(null);

  // 会话 id：同一页面生命周期内复用，让模型保留上下文
  const sessionIdRef = useRef<string>(newSessionId());
  // 每轮已应用的最大事件序号，轮询时作为 after 参数
  const seqRef = useRef<Record<string, number>>({});
  // 最新 turns 的同步副本：轮询回调里读它，避免闭包拿到旧数组
  const turnsRef = useRef<ChatTurn[]>([]);
  // 消息流容器与「是否贴底」标记
  const streamRef = useRef<HTMLDivElement>(null);
  // 请求防重入：双击/连按 Enter 时只允许一份启动或停止请求在途
  const sendGuardRef = useRef(false);
  const stopGuardRef = useRef(false);
  const stickRef = useRef(true);

  // 每次渲染后同步副本；replaceTurn 也会同步写，保证轮询不丢新状态
  useEffect(() => {
    turnsRef.current = turns;
  }, [turns]);

  /** 以 turnsRef 为基准替换一轮状态，同时更新 state 和同步副本。 */
  const replaceTurn = useCallback((turnId: string, update: (turn: ChatTurn) => ChatTurn) => {
    const next = turnsRef.current.map((turn) => (turn.id === turnId ? update(turn) : turn));
    turnsRef.current = next;
    setTurns(next);
  }, []);

  /** 读取 AI 可用性；失败时保留旧值，只记录错误。 */
  const refreshStatus = useCallback(async () => {
    setStatusLoading(true);
    try {
      const info = await getAiStatus();
      setAiInfo(info);
      setStatusError(null);
    } catch (caught) {
      setStatusError(describeError(caught));
    } finally {
      setStatusLoading(false);
    }
  }, []);

  // 首屏读一次模型信息
  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  // 当前仍在执行的轮次：同一时间只允许一轮，避免对话上下文交叉
  const activeTurn = useMemo(
    () => turns.find((turn) => turn.runId !== null && !isTerminal(turn.state.status)) ?? null,
    [turns],
  );
  const activeRunId = activeTurn?.runId ?? null;
  const activeTurnId = activeTurn?.id ?? null;

  // 轮询当前 run：先取增量事件，再用快照字段校正状态
  useEffect(() => {
    if (activeRunId === null || activeTurnId === null) return;
    let cancelled = false;
    let inFlight = false;
    const tick = async () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      try {
        const snapshot = await getAiRun(activeRunId, seqRef.current[activeTurnId] ?? 0);
        if (cancelled) return;
        const current = turnsRef.current.find((turn) => turn.id === activeTurnId);
        if (!current) return;
        const nextState = applySnapshot(current.state, snapshot);
        seqRef.current[activeTurnId] = nextState.lastSeq;
        replaceTurn(activeTurnId, (turn) => ({
          ...turn,
          state: nextState,
          transportError: null,
        }));
      } catch (caught) {
        if (!cancelled) {
          replaceTurn(activeTurnId, (turn) => ({
            ...turn,
            transportError: describeError(caught),
          }));
        }
      } finally {
        inFlight = false;
      }
    };
    // 立即拉一次，随后按固定间隔补齐；终态后 activeTurn 变 null，effect 自动清理
    void tick();
    const timer = window.setInterval(() => void tick(), POLL_INTERVAL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [activeRunId, activeTurnId, replaceTurn]);

  // 新内容到达时贴底滚动；用户主动上翻后不再打扰
  useEffect(() => {
    const element = streamRef.current;
    if (element && stickRef.current) {
      element.scrollTop = element.scrollHeight;
    }
  }, [turns]);

  /** 发送一条指令：先插入占位气泡，再换成服务端快照。 */
  const handleSend = async () => {
    const instruction = input.trim();
    if (!instruction || sendGuardRef.current) return;
    // 以 turnsRef 为准判断是否有 run 在跑，避免使用上一帧的 activeTurn
    const running = turnsRef.current.some(
      (turn) => turn.runId !== null && !isTerminal(turn.state.status),
    );
    if (running) return;
    sendGuardRef.current = true;
    const turnId = newSessionId();
    const placeholder: ChatTurn = {
      id: turnId,
      runId: null,
      instruction,
      startedAtMs: Date.now(),
      state: emptyState(),
      transportError: null,
    };
    const nextTurns = [...turnsRef.current, placeholder];
    turnsRef.current = nextTurns;
    setTurns(nextTurns);
    setInput("");
    setSending(true);
    try {
      const snapshot = await startAiRun(instruction, sessionIdRef.current);
      const initialState = applySnapshot(emptyState(), snapshot);
      seqRef.current[turnId] = initialState.lastSeq;
      replaceTurn(turnId, (turn) => ({
        ...turn,
        runId: snapshot.run_id,
        state: initialState,
        transportError: null,
      }));
    } catch (caught) {
      const message = describeError(caught);
      replaceTurn(turnId, (turn) => ({
        ...turn,
        state: { ...turn.state, status: "failed", error: message },
        transportError: message,
      }));
    } finally {
      sendGuardRef.current = false;
      setSending(false);
    }
  };

  /** 停止当前 run；取消结果同样以服务端快照为准。 */
  const handleStop = async () => {
    if (stopGuardRef.current) return;
    const current = turnsRef.current.find((turn) => turn.id === activeTurn?.id);
    if (!current?.runId) return;
    stopGuardRef.current = true;
    setStopping(true);
    try {
      const snapshot = await cancelAiRun(current.runId);
      const nextState = applySnapshot(current.state, snapshot);
      seqRef.current[current.id] = nextState.lastSeq;
      replaceTurn(current.id, (turn) => ({
        ...turn,
        state: nextState,
        transportError: null,
      }));
    } catch (caught) {
      replaceTurn(current.id, (turn) => ({
        ...turn,
        transportError: describeError(caught),
      }));
    } finally {
      stopGuardRef.current = false;
      setStopping(false);
    }
  };

  /** 确认成功后用服务端快照接管，继续由轮询推进。 */
  const handleConfirmed = (snapshot: RunSnapshot) => {
    if (!activeTurn) return;
    const current = turnsRef.current.find((turn) => turn.id === activeTurn.id);
    if (!current) return;
    const nextState = applySnapshot(current.state, snapshot);
    seqRef.current[current.id] = nextState.lastSeq;
    replaceTurn(current.id, (turn) => ({
      ...turn,
      state: nextState,
      transportError: null,
    }));
    setDismissedToken(null);
  };

  /** 开新会话：只在没有执行中的 run 时允许，避免旧 run 被丢在后台。 */
  const handleNewConversation = () => {
    if (activeTurn !== null || sending) return;
    turnsRef.current = [];
    setTurns([]);
    seqRef.current = {};
    sessionIdRef.current = newSessionId();
    setDismissedToken(null);
    setInput("");
  };

  // Enter 发送、Shift+Enter 换行；发送中的判断交给 handleSend
  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void handleSend();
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
            onClick={() => void refreshStatus()}
            disabled={statusLoading}
          >
            {statusLoading ? "读取中…" : "刷新状态"}
          </button>
          <button
            type="button"
            className="btn btn-soft"
            onClick={handleNewConversation}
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
              onClick={() => setDismissedToken(null)}
            >
              重新打开确认
            </button>
            <button
              type="button"
              className="btn btn-soft"
              onClick={() => void handleStop()}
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
            void handleSend();
          }}
        >
          <textarea
            className="ai-chat-input"
            value={input}
            onChange={(event) => setInput(event.target.value)}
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
                  onClick={() => void handleStop()}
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
          onClose={() => setDismissedToken(pending.token)}
          onConfirmed={handleConfirmed}
        />
      ) : null}
    </section>
  );
}