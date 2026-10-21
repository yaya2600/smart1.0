//! 监听器数据源 hook：从 teamserver 拉取真实监听器列表。
//!
//! 行为约定：
//! - 首次挂载立即拉取一次，之后按 REFRESH_INTERVAL_MS 周期刷新；
//! - 拉取失败时保留上一次成功的数据，只把 error 暴露给界面提示；
//! - 页面隐藏时暂停轮询，回到前台立即补一次；
//! - 响应必须是数组，避免服务端异常返回把界面渲染成空白。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, withTimeout } from "./apiClient";
import type { ApiListenerSummary } from "./listenerTypes";

/** 轮询间隔，单位毫秒。取 8000：监听器状态变化不频繁，避免无谓请求。 */
const REFRESH_INTERVAL_MS = 8_000;

/** 单次请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 监听器列表接口路径。 */
const LISTENERS_PATH = "/api/v1/listeners";

export interface UseListenersResult {
  /** 当前展示的监听器列表 */
  listeners: ApiListenerSummary[];
  /** 首屏是否仍在加载；首轮返回后恒为 false */
  loading: boolean;
  /** 是否有请求正在进行（用于刷新按钮禁用态） */
  refreshing: boolean;
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
  /** 最近一次成功拉取的时刻（毫秒时间戳）；从未成功为 null */
  lastUpdated: number | null;
  /** 手动触发一次刷新 */
  refresh: () => Promise<void>;
  /** 用写操作返回的真实摘要替换同名项；不存在时追加到末尾 */
  upsertListener: (listener: ApiListenerSummary) => void;
  /** 删除成功后立即从列表移除，避免等待下一轮轮询 */
  removeListener: (name: string) => void;
}

/** 监听器数据源 hook。 */
export function useListeners(): UseListenersResult {
  const [listeners, setListeners] = useState<ApiListenerSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastUpdated, setLastUpdated] = useState<number | null>(null);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 防止轮询与手动刷新叠在一起发出重复请求
  const inFlightRef = useRef(false);

  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    setRefreshing(true);
    try {
      const data = await withTimeout(
        apiGetJson<ApiListenerSummary[]>(LISTENERS_PATH),
        REQUEST_TIMEOUT_MS,
      );
      if (!Array.isArray(data)) {
        throw new Error("监听器接口返回格式异常：期望数组");
      }
      if (!mountedRef.current) return;
      setListeners(data);
      setError(null);
      setLastUpdated(Date.now());
    } catch (err) {
      if (!mountedRef.current) return;
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
    } finally {
      inFlightRef.current = false;
      if (mountedRef.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, []);

  // 写操作返回的是 teamserver 的权威摘要，先就地更新，再触发整表刷新。
  const upsertListener = useCallback((listener: ApiListenerSummary) => {
    setListeners((previous) => {
      const index = previous.findIndex((item) => item.name === listener.name);
      if (index === -1) return [...previous, listener];
      const next = [...previous];
      next[index] = listener;
      return next;
    });
    setLastUpdated(Date.now());
  }, []);

  // 删除接口返回 204，没有响应体；按名称移除即可反映真实结果。
  const removeListener = useCallback((name: string) => {
    setListeners((previous) => previous.filter((item) => item.name !== name));
    setLastUpdated(Date.now());
  }, []);

  useEffect(() => {
    mountedRef.current = true;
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
      mountedRef.current = false;
      stopPolling();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return {
    listeners,
    loading,
    refreshing,
    error,
    lastUpdated,
    refresh: fetchOnce,
    upsertListener,
    removeListener,
  };
}