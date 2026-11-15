//! 交互终端 hook：向 agent 下发命令并按游标增量拉取输出。
//!
//! 设计取舍：不用 WebSocket 而用「下发任务 + 游标轮询」。理由：
//! - agent 响应已由 core 落 SQLite，`since` 游标能保证只取新增行，无重复；
//! - 前端没有长连接也能拿到完整历史（游标归零全量重放），刷新页面不丢上下文；
//! - v2 起 `agent_task` / `agent_output` 命令直调 `Arc<Core>`，进程内不需要 WS 通道。
import { useCallback, useEffect, useRef, useState } from "react";
import { fetchAgentOutput, taskAgent, type AgentTaskKind } from "./agentApi";
import type { AgentOutputEntry } from "./agentTypes";

/** 输出轮询间隔，单位毫秒。取 1500：命令通常几秒内回，1.5 秒足够跟手。 */
const POLL_INTERVAL_MS = 1500;

/** 单次请求超时，单位毫秒。 */
const REQUEST_TIMEOUT_MS = 10000;

/** 单次轮询最多合并的条目数，防止一次刷入过多导致界面卡顿。 */
const MAX_ENTRIES_PER_POLL = 200;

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
  run: (commandLine: string, kind?: AgentTaskKind) => Promise<void>;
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
 * @param agentId 目标 agent id；为空字符串时 hook 处于空闲状态（不轮询）。
 * @param autoPoll 是否自动轮询，默认 true。文件浏览等场景可关掉。
 */
export function useTerminal(agentId: string, autoPoll = true): UseTerminalResult {
  const [entries, setEntries] = useState<AgentOutputEntry[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);

  // 游标用 ref 保存：轮询回调每轮都要读最新值，但不希望因此重建定时器。
  const cursorRef = useRef<number | undefined>(undefined);
  const pollingRef = useRef(false);
  const disposedRef = useRef(false);
  // 当前生效的 agent：切换目标后，上一目标迟到的响应必须丢弃。
  // 只用一个布尔量不够——新目标的 effect 会把它重置为 false，
  // 旧请求的 catch 随后就能穿透守卫，把上一个 agent 的 404 显示给用户。
  const activeAgentRef = useRef(agentId);

  const appendEntries = useCallback((incoming: AgentOutputEntry[]) => {
    if (incoming.length === 0) return;
    setEntries((previous) => {
      const merged = previous.concat(incoming);
      // 只保留尾部一段：终端不需要无限回放，避免长时间挂着内存膨胀。
      return merged.length > 500 ? merged.slice(merged.length - 500) : merged;
    });
  }, []);

  const pollOnce = useCallback(async () => {
    // 防重入：慢网络下上一轮还没回来时，不要并发再发一轮。
    if (pollingRef.current || disposedRef.current) return;
    pollingRef.current = true;
    try {
      const page = await withTimeout(
        fetchAgentOutput(agentId, cursorRef.current),
        REQUEST_TIMEOUT_MS,
      );
      // 组件已卸载，或目标已切走：这批数据属于旧 agent，直接丢弃。
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      // 游标推进到本批最大行号；服务端保证严格大于才返回，因此不会重复。
      for (const entry of page.entries) {
        if (entry.id > (cursorRef.current ?? -1)) {
          cursorRef.current = entry.id;
        }
      }
      appendEntries(page.entries.slice(0, MAX_ENTRIES_PER_POLL));
      setError(null);
    } catch (err) {
      if (disposedRef.current || activeAgentRef.current !== agentId) return;
      // 轮询失败不中断定时器：agent 可能正掉线，下次轮询继续尝试。
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      pollingRef.current = false;
    }
  }, [agentId, appendEntries]);

  const run = useCallback(
    async (commandLine: string, kind: AgentTaskKind = "shell") => {
      const trimmed = commandLine.trim();
      if (!trimmed || !agentId) return;
      setPending(true);
      setError(null);
      try {
        await withTimeout(taskAgent(agentId, trimmed, kind), REQUEST_TIMEOUT_MS);
        // 立即拉一次，让回显尽快出现（不等待下一个轮询周期）。
        await pollOnce();
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setPending(false);
      }
    },
    [agentId, pollOnce],
  );

/**
 * 清空本地输出视野。
 *
 * 刻意**不重置游标**：游标代表「已经展示过的最新一条」，清屏只是把视野倒回
 * 空态。若在这里把 cursorRef 归零，下一轮轮询会把该 agent 的全部历史一次性
 * 重放（实测单个 agent 可累积 20+ 条，长时间挂着会到几百条），表现为清屏后
 * 瞬间刷屏，与「清屏」的直觉相反。
 *
 * 因此清屏后的恢复路径是「发一条新命令」，而不是自动重放。
 * 该行为由 cdp-terminal-extra.mjs 的「清屏」用例固化。
 */
  const clear = useCallback(() => {
    setEntries([]);
    setError(null);
  }, []);

  // 切换 agent 时重置游标与本地输出：游标是「agent 维度」的，换人必须归零。
  useEffect(() => {
    activeAgentRef.current = agentId;
    disposedRef.current = false;
    cursorRef.current = undefined;
    setEntries([]);
    setError(null);
    return () => {
      disposedRef.current = true;
    };
  }, [agentId]);

  // 自动轮询 + 页面可见性联动（与 useSessions 一致）。
  useEffect(() => {
    if (!agentId || !autoPoll) return;
    let timer: ReturnType<typeof setInterval> | undefined;

    const startPolling = () => {
      if (timer !== undefined) return;
      timer = setInterval(() => {
        void pollOnce();
      }, POLL_INTERVAL_MS);
    };
    const stopPolling = () => {
      if (timer === undefined) return;
      clearInterval(timer);
      timer = undefined;
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void pollOnce();
        startPolling();
      } else {
        stopPolling();
      }
    };

    void pollOnce();
    startPolling();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [agentId, autoPoll, pollOnce]);

  return { entries, error, pending, clear, run };
}
