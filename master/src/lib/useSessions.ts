//! 会话数据源 hook：从 teamserver 拉取真实 agent 记录。
//!
//! 行为约定：
//! - 首次挂载立即拉一次；之后按 REFRESH_INTERVAL_MS 周期刷新，让「最后心跳」
//!   一列有时间推进的效果（与每 2 秒心跳的 agent 节奏匹配）。
//! - 拉取失败（teamserver 未启动 / API key 不对）时保留上一次成功的数据，
//!   仅把 error 暴露给界面提示，不用空数据覆盖已有内容。
//! - 从未成功过且当前失败时，回落到演示数据，保证界面不是白屏。
//! - 页面隐藏时暂停轮询，回到前台再恢复，避免无谓请求。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson } from "./apiClient";
import { MOCK_SESSIONS, type SessionRecord } from "../data/mockSessions";
import { toSessionRecords, type ApiAgentInfo } from "./sessionMapper";

/** 轮询间隔，单位毫秒。取 3000：agent 默认 2 秒心跳，3 秒刷新足够跟上。 */
const REFRESH_INTERVAL_MS = 3000;

/** 拉取超时，单位毫秒。取 8000：与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8000;

/** teamserver agent 列表接口路径。 */
const AGENTS_PATH = "/api/v1/agents";

export interface UseSessionsResult {
  /** 当前展示的会话列表 */
  sessions: SessionRecord[];
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
  /** true 表示当前展示的是演示数据而非真实数据 */
  usingFallback: boolean;
  /** 手动触发一次刷新（页脚「同步」按钮用） */
  refresh: () => Promise<void>;
}

/** 带超时的 Promise 竞赛：超时即拒绝，避免界面永久转圈。 */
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

/** 会话数据源 hook。 */
export function useSessions(): UseSessionsResult {
  const [sessions, setSessions] = useState<SessionRecord[]>(MOCK_SESSIONS);
  const [error, setError] = useState<string | null>(null);
  const [usingFallback, setUsingFallback] = useState(true);
  // 用 ref 记录「是否曾经成功过」，避免闭包捕获过期状态。
  const everSucceeded = useRef(false);

  const fetchOnce = useCallback(async () => {
    try {
      const agents = await withTimeout(apiGetJson<ApiAgentInfo[]>(AGENTS_PATH), REQUEST_TIMEOUT_MS);
      // 用收到数据的时刻统一计算「最后心跳」差值，保证同一行内多个时间字段一致。
      const now = Date.now();
      setSessions(toSessionRecords(agents, now));
      setError(null);
      setUsingFallback(false);
      everSucceeded.current = true;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
      // 从未成功过：展示演示数据，保证界面可用。
      if (!everSucceeded.current) {
        setUsingFallback(true);
      }
    }
  }, []);

  // 首次加载 + 周期轮询 + 页面可见性联动。
  useEffect(() => {
    let timer: ReturnType<typeof setInterval> | undefined;

    const startPolling = () => {
      if (timer !== undefined) return;
      timer = setInterval(() => {
        void fetchOnce();
      }, REFRESH_INTERVAL_MS);
    };

    const stopPolling = () => {
      if (timer === undefined) return;
      clearInterval(timer);
      timer = undefined;
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void fetchOnce();
        startPolling();
      } else {
        stopPolling();
      }
    };

    void fetchOnce();
    startPolling();
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return { sessions, error, usingFallback, refresh: fetchOnce };
}
