// 监听器数据源 hook：经 Tauri command 拉取真实监听器列表，事件驱动更新（零轮询）。
//
// 行为约定：
// - 首次挂载、回到前台、写操作后或收到后端 `agent:event` 时刷新，无定时轮询；
// - 拉取失败时保留上一次成功的数据，只把 error 暴露给界面提示；
// - 返回值必须是数组，避免后端异常返回把界面渲染成空白。
import { useCallback, useEffect, useRef, useState } from "react";
import { listenerList, withTimeout } from "./commands";
import { onAgentEvent, type Unlisten } from "./events";
import type { ApiListenerSummary } from "./listenerTypes";

/** 事件刷新防抖窗口，单位毫秒。 */
const EVENT_DEBOUNCE_MS = 250;

/** 单次调用超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

export interface UseListenersResult {
  /** 当前展示的监听器列表 */
  listeners: ApiListenerSummary[];
  /** 首屏是否仍在加载；首轮返回后恒为 false */
  loading: boolean;
  /** 是否有请求正在进行（用于刷新按钮禁用态） */
  refreshing: boolean;
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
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
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 防止轮询与手动刷新叠在一起发出重复调用
  const inFlightRef = useRef(false);
  // 在途期间收到的事件/手动刷新先排队，结束后补发一轮，避免旧列表被吞掉更新
  const queuedRef = useRef(false);

  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) {
      queuedRef.current = true;
      return;
    }
    inFlightRef.current = true;
    setRefreshing(true);
    try {
      const data = await withTimeout(listenerList<ApiListenerSummary[]>(), REQUEST_TIMEOUT_MS);
      if (!Array.isArray(data)) {
        throw new Error("监听器列表返回格式异常：期望数组");
      }
      if (!mountedRef.current) return;
      setListeners(data);
      setError(null);
    } catch (err) {
      if (!mountedRef.current) return;
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
    } finally {
      inFlightRef.current = false;
      if (mountedRef.current) {
        setLoading(false);
        setRefreshing(false);
        if (queuedRef.current) {
          queuedRef.current = false;
          void fetchOnce();
        }
      } else {
        queuedRef.current = false;
      }
    }
  }, []);

  // 写操作返回的是 Core 的权威摘要，先就地更新，再触发整表刷新。
  const upsertListener = useCallback((listener: ApiListenerSummary) => {
    setListeners((previous) => {
      const index = previous.findIndex((item) => item.name === listener.name);
      if (index === -1) return [...previous, listener];
      const next = [...previous];
      next[index] = listener;
      return next;
    });
  }, []);

  // 删除成功后立即从列表移除，避免界面短暂显示已不存在的监听器。
  const removeListener = useCallback((name: string) => {
    setListeners((previous) => previous.filter((item) => item.name !== name));
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    let debounceTimer: ReturnType<typeof setTimeout> | undefined;
    let unlisten: Unlisten | undefined;

    const scheduleRefresh = () => {
      if (!mountedRef.current || document.visibilityState !== "visible") return;
      if (debounceTimer !== undefined) return;
      debounceTimer = setTimeout(() => {
        debounceTimer = undefined;
        void fetchOnce();
      }, EVENT_DEBOUNCE_MS);
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void fetchOnce();
      }
    };

    void fetchOnce();
    document.addEventListener("visibilitychange", onVisibilityChange);
    void onAgentEvent(() => scheduleRefresh())
      .then((fn) => {
        if (!mountedRef.current) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});

    return () => {
      mountedRef.current = false;
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      unlisten?.();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return {
    listeners,
    loading,
    refreshing,
    error,
    refresh: fetchOnce,
    upsertListener,
    removeListener,
  };
}
