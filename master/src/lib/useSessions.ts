//! 会话数据源 hook：从 teamserver 拉取真实 agent 记录。
//!
//! 行为约定：
//! - 首次挂载立即拉一次；之后按 REFRESH_INTERVAL_MS 周期刷新，让「最后心跳」
//!   一列有时间推进的效果（与每 2 秒心跳的 agent 节奏匹配）。
//! - 拉取失败时保留上一次成功的数据，仅把 error 暴露给界面提示；
//!   从未成功过则保持空列表，绝不注入演示数据。
//! - 页面隐藏时暂停轮询，回到前台再恢复，避免无谓请求。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, withTimeout } from "./apiClient";
import { toSessionRecords, type ApiAgentInfo } from "./sessionMapper";
import type { SessionRecord } from "./sessionTypes";

/** 轮询间隔，单位毫秒。取 3000：agent 默认 2 秒心跳，3 秒刷新足够跟上。 */
const REFRESH_INTERVAL_MS = 3000;

/** 拉取超时，单位毫秒。取 8000：与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8000;

/** teamserver agent 列表接口路径。 */
const AGENTS_PATH = "/api/v1/agents";

export interface UseSessionsResult {
  /** 当前展示的真实会话列表；请求失败且从未成功时为空数组 */
  sessions: SessionRecord[];
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
  /** 首轮请求是否仍在进行；用于区分「加载中」与「确实没有会话」 */
  loading: boolean;
  /** 最近一次成功同步的本地时间戳，单位毫秒；null 表示从未成功 */
  lastSyncedAt: number | null;
  /** 手动触发一次刷新（页脚刷新按钮用） */
  refresh: () => Promise<void>;
}

/** 会话数据源 hook。 */
export function useSessions(): UseSessionsResult {
  const [sessions, setSessions] = useState<SessionRecord[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [lastSyncedAt, setLastSyncedAt] = useState<number | null>(null);
  // 组件卸载后不再写状态，避免开发模式 StrictMode 双挂载时产生过期更新。
  const disposedRef = useRef(false);

  const fetchOnce = useCallback(async () => {
    try {
      const agents = await withTimeout(apiGetJson<ApiAgentInfo[]>(AGENTS_PATH), REQUEST_TIMEOUT_MS);
      if (disposedRef.current) return;
      // 用收到数据的时刻统一计算「最后心跳」差值，保证同一行内多个时间字段一致。
      const now = Date.now();
      setSessions(toSessionRecords(agents, now));
      setError(null);
      setLastSyncedAt(now);
    } catch (err) {
      if (disposedRef.current) return;
      // 失败时只记录错误，保留上一次成功的数据；没有成功过就继续显示空列表。
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      if (!disposedRef.current) setLoading(false);
    }
  }, []);

  // 首次加载 + 周期轮询 + 页面可见性联动。
  useEffect(() => {
    disposedRef.current = false;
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
      disposedRef.current = true;
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return { sessions, error, loading, lastSyncedAt, refresh: fetchOnce };
}
