//! 交互终端 hook：向 agent 下发命令，订阅 `agent:event`（80ms 防抖）增量拉取输出。
//!
//! 设计取舍（WP-1.3）：
//! - 正常回执走 Tauri `agent:event` 推送 + 80ms 防抖合并批量 `agent_output` 增量拉取；
//! - 删掉旧 1500ms 高频轮询，只保留 15s 低频对账（页面切后台时暂停），既省 CPU 又防漏包；
//! - 游标只增不减，`clear()` 仅清空本地视野不重置游标，避免清屏后重放历史刷屏。
import { useCallback, useEffect, useRef, useState } from "react";
import { fetchAgentOutput, taskAgent, type AgentTaskKind, type TaskAgentOptions } from "./agentApi";
import type { AgentOutputEntry } from "./agentTypes";
import { onAgentEvent, type Unlisten } from "./events";
import { matchesAgentOutputEvent } from "./terminalEventMatch";

/** 事件触发增量拉取的防抖窗口（毫秒）：把连续多条回执合并成一次 SQLite 读取。 */
const EVENT_DEBOUNCE_MS = 80;

/** 低频兜底对账间隔（毫秒）：仅用于事件极端丢失时兜底，切后台暂停。 */
const RECONCILE_INTERVAL_MS = 15_000;

/** 单次请求超时，单位毫秒。 */
const REQUEST_TIMEOUT_MS = 10_000;

/** 单次拉取最多合并的条目数，防止一次刷入过多导致界面卡顿。 */
const MAX_ENTRIES_PER_POLL = 200;

/** 终端本地保留的最大条目数。 */
const MAX_RETAINED_ENTRIES = 500;

export interface UseTerminalResult {
  /** 已收到的输出条目，按到达顺序追加（最新在末尾）。 */
  entries: AgentOutputEntry[];
  /** 最近一次错误信息；null 表示正常。 */
  error: string | null;
  /** 是否有命令正在等待输出。 */
  pending: boolean;
  /** 清空本地输出（不影响服务端历史）。 */
  clear: () => void;
  /**
   * 执行一条命令。
   *
   * @param commandLine 命令行，如 `whoami`
   * @param kind 命令类别：`shell`（默认）或 `screenshot`
   */
  run: (commandLine: string, kind?: AgentTaskKind, options?: TaskAgentOptions) => Promise<void>;
}

/** 带超时的 Promise 竞赛，与 useSessions 保持一致的处理方式。 */
async function withTimeout<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => reject(new Error(`request timed out after ${timeoutMs}ms`)), timeoutMs);
      }),
    ]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}

/**
 * 交互终端 hook。
 *
 * @param agentId 目标 agent id；为空字符串时 hook 处于空闲状态。
 * @param active 是否处于可见活跃态，默认 true；隐藏时停掉事件拉取与低频对账，切回立即补拉。
 */
export function useTerminal(agentId: string, active = true): UseTerminalResult {
  const [entries, setEntries] = useState<AgentOutputEntry[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  // 游标用 ref 保存：回调每轮都要读最新值，但不希望因此重建订阅。
  const cursorRef = useRef<number | undefined>(undefined);
  const pollingRef = useRef(false);
  // 拉取在途期间若又收到新事件，记下补拉标记，避免丢掉尾部回执。
  const dirtyRef = useRef(false);
  const disposedRef = useRef(false);
  const activeAgentRef = useRef(agentId);

  const appendEntries = useCallback((incoming: AgentOutputEntry[]) => {
    if (incoming.length === 0) return;
    setEntries((previous) => {
      const merged = previous.concat(incoming);
      return merged.length > MAX_RETAINED_ENTRIES
        ? merged.slice(merged.length - MAX_RETAINED_ENTRIES)
        : merged;
    });
  }, []);

  const pollOnce = useCallback(async () => {
    if (disposedRef.current) return;
    if (pollingRef.current) {
      dirtyRef.current = true;
      return;
    }
    pollingRef.current = true;
    dirtyRef.current = false;
    try {
      const page = await withTimeout(fetchAgentOutput(agentId, cursorRef.current), REQUEST_TIMEOUT_MS);
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      for (const entry of page.entries) {
        if (entry.id > (cursorRef.current ?? -1)) {
          cursorRef.current = entry.id;
        }
      }
      appendEntries(page.entries.slice(0, MAX_ENTRIES_PER_POLL));
      setError(null);
    } catch (err) {
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      pollingRef.current = false;
      if (dirtyRef.current && !disposedRef.current && activeAgentRef.current === agentId) {
        dirtyRef.current = false;
        void pollOnce();
      }
    }
  }, [agentId, appendEntries]);

  const run = useCallback(
    async (commandLine: string, kind: AgentTaskKind = "shell", options: TaskAgentOptions = {}) => {
      const trimmed = commandLine.trim();
      if (!trimmed || !agentId) return;
      setPending(true);
      setError(null);
      try {
        await withTimeout(taskAgent(agentId, trimmed, kind, options), REQUEST_TIMEOUT_MS);
        await pollOnce();
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setPending(false);
      }
    },
    [agentId, pollOnce],
  );

  /** 清空本地输出视野；刻意不重置游标，避免清屏后历史全量重放刷屏。 */
  const clear = useCallback(() => {
    setEntries([]);
    setError(null);
  }, []);

  // 切换 agent 时重置游标与本地输出：游标是「agent 维度」的，换人必须归零。
  useEffect(() => {
    activeAgentRef.current = agentId;
    disposedRef.current = false;
    dirtyRef.current = false;
    cursorRef.current = undefined;
    setEntries([]);
    setError(null);
    return () => {
      disposedRef.current = true;
    };
  }, [agentId]);

  // 事件驱动（agent:event + 80ms 防抖）+ 15s 低频对账（后台暂停）。
  useEffect(() => {
    if (!agentId || !active) return;
    let cancelled = false;
    let unlisten: Unlisten | null = null;
    let debounceTimer: ReturnType<typeof setTimeout> | undefined;
    let reconcileTimer: ReturnType<typeof setInterval> | undefined;

    const scheduleFetch = () => {
      if (cancelled || debounceTimer !== undefined) return;
      debounceTimer = setTimeout(() => {
        debounceTimer = undefined;
        if (!cancelled) void pollOnce();
      }, EVENT_DEBOUNCE_MS);
    };

    const startReconcile = () => {
      if (reconcileTimer !== undefined) return;
      reconcileTimer = setInterval(() => {
        void pollOnce();
      }, RECONCILE_INTERVAL_MS);
    };

    const stopReconcile = () => {
      if (reconcileTimer === undefined) return;
      clearInterval(reconcileTimer);
      reconcileTimer = undefined;
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void pollOnce();
        startReconcile();
      } else {
        stopReconcile();
      }
    };

    void onAgentEvent((payload) => {
      if (cancelled) return;
      if (matchesAgentOutputEvent(payload, agentId)) {
        scheduleFetch();
      }
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // 非 Tauri 预览环境下事件桥不可用，靠 15s 对账与 run 后直拉兜底。
      });

    void pollOnce();
    if (document.visibilityState === "visible") {
      startReconcile();
    }
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      cancelled = true;
      unlisten?.();
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      stopReconcile();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [agentId, active, pollOnce]);

  return { entries, error, pending, clear, run };
}
