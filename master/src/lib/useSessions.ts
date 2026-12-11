//! 会话数据源 hook：经 Tauri command 拉取真实 agent 记录 + 订阅 `agent:event` 实时更新。
//!
//! 行为约定：
//! - 首次挂载立即拉一次，同时订阅 `agent:event`（250ms 防抖），有上下线/回调即刻刷新；
//! - 后台保留 15s 低频对账（仅前台可见时运行），用于推进「最后心跳」相对时间文案；
//! - 拉取失败时保留上一次成功的数据，仅把 error 暴露给界面提示；
//!   从未成功过则保持空列表，绝不注入演示数据。
import { useCallback, useEffect, useRef, useState } from "react";
import { agentList, withTimeout } from "./commands";
import { onAgentEvent, type Unlisten } from "./events";
import { toSessionRecordsFromTriples } from "./sessionMapper";
import type { SessionRecord } from "./sessionTypes";

/** 事件触发防抖窗口，单位毫秒：合并短时间内的连续回执/心跳广播。 */
const EVENT_DEBOUNCE_MS = 250;

/** 低频对账间隔，单位毫秒：用于刷新相对心跳时间，替代旧 3s 高频轮询。 */
const RECONCILE_INTERVAL_MS = 15_000;

/** 拉取超时，单位毫秒。取 8000：与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8000;

export interface UseSessionsResult {
  /** 当前展示的真实会话列表；请求失败且从未成功时为空数组 */
  sessions: SessionRecord[];
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
  /** 首轮请求是否仍在进行；用于区分「加载中」与「确实没有会话」 */
  loading: boolean;
  /** 手动触发一次刷新（页脚刷新按钮用） */
  refresh: () => Promise<void>;
}

/** 会话数据源 hook。 */
export function useSessions(): UseSessionsResult {
  const [sessions, setSessions] = useState<SessionRecord[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  // 组件卸载后不再写状态，避免开发模式 StrictMode 双挂载时产生过期更新。
  const disposedRef = useRef(false);
  const inFlightRef = useRef(false);
  const queuedRef = useRef(false);

  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) {
      queuedRef.current = true;
      return;
    }
    inFlightRef.current = true;
    try {
      // agent_list 返回 [AgentRecord, listener, kind] 三元组数组。
      const agents = await withTimeout(agentList<unknown[]>(), REQUEST_TIMEOUT_MS);
      if (disposedRef.current) return;
      // 用收到数据的时刻统一计算「最后心跳」差值，保证同一行内多个时间字段一致。
      const now = Date.now();
      setSessions(toSessionRecordsFromTriples(agents, now));
      setError(null);
    } catch (err) {
      if (disposedRef.current) return;
      // 失败时只记录错误，保留上一次成功的数据；没有成功过就继续显示空列表。
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      inFlightRef.current = false;
      if (!disposedRef.current) {
        setLoading(false);
        if (queuedRef.current) {
          queuedRef.current = false;
          void fetchOnce();
        }
      }
    }
  }, []);

  // 首次加载 + 事件驱动刷新 + 15s 低频对账（后台暂停）。
  useEffect(() => {
    disposedRef.current = false;
    let reconcileTimer: ReturnType<typeof setInterval> | undefined;
    let debounceTimer: ReturnType<typeof setTimeout> | undefined;
    let unlisten: Unlisten | undefined;

    const scheduleEventRefresh = () => {
      if (disposedRef.current || document.visibilityState !== "visible") return;
      if (debounceTimer !== undefined) return;
      debounceTimer = setTimeout(() => {
        debounceTimer = undefined;
        void fetchOnce();
      }, EVENT_DEBOUNCE_MS);
    };

    const startReconcile = () => {
      if (reconcileTimer !== undefined) return;
      reconcileTimer = setInterval(() => {
        void fetchOnce();
      }, RECONCILE_INTERVAL_MS);
    };

    const stopReconcile = () => {
      if (reconcileTimer === undefined) return;
      clearInterval(reconcileTimer);
      reconcileTimer = undefined;
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void fetchOnce();
        startReconcile();
      } else {
        stopReconcile();
      }
    };

    void fetchOnce();
    startReconcile();
    document.addEventListener("visibilitychange", onVisibilityChange);
    void onAgentEvent(() => scheduleEventRefresh())
      .then((fn) => {
        if (disposedRef.current) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // 非 Tauri 预览环境无事件桥，继续靠低频对账兜底。
      });

    return () => {
      disposedRef.current = true;
      stopReconcile();
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      unlisten?.();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return { sessions, error, loading, refresh: fetchOnce };
}
