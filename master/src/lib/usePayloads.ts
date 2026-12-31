// 载荷列表数据源 hook：从本机 Core 拉取已构建载荷，事件驱动更新（零后台轮询）。
//
// 载荷在构建完成、导入或删除时由后端通过 `agent:event`（Event=5）推送通知，
// 前端即时刷新，同时保留首屏加载与回到前台补拉一次，彻底消除定时轮询空转。
import { useCallback, useEffect, useRef, useState } from "react";
import { onAgentEvent, type Unlisten } from "./events";
import { listPayloads } from "./payloadActions";
import { parsePayloadBuildEvent, shouldRefreshPayloadList } from "./payloadEvent";
import type { ApiPayloadSummary } from "./payloadTypes";

/** 收到载荷变更事件后的合并防抖窗口（毫秒）。 */
const EVENT_DEBOUNCE_MS = 150;

export interface UsePayloadsResult {
  /** 当前展示的载荷列表 */
  payloads: ApiPayloadSummary[];
  /** 首屏是否仍在加载；首轮返回后恒为 false */
  loading: boolean;
  /** 是否有请求正在进行（用于刷新按钮禁用态） */
  refreshing: boolean;
  /** 最近一次错误信息；null 表示当前状态正常 */
  error: string | null;
  /** 手动触发一次刷新 */
  refresh: () => Promise<void>;
}

/** 载荷列表数据源 hook。 */
export function usePayloads(): UsePayloadsResult {
  const [payloads, setPayloads] = useState<ApiPayloadSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 防止轮询与手动刷新叠在一起发出重复请求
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
      const data = await listPayloads();
      if (!mountedRef.current) return;
      setPayloads(data);
      setError(null);
    } catch (err) {
      if (!mountedRef.current) return;
      setError(err instanceof Error ? err.message : String(err));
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

  useEffect(() => {
    mountedRef.current = true;
    let unlisten: Unlisten | undefined;
    let debounceTimer: ReturnType<typeof setTimeout> | undefined;

    const scheduleRefresh = () => {
      if (!mountedRef.current || debounceTimer !== undefined) return;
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
    void onAgentEvent((payload) => {
      const event = parsePayloadBuildEvent(payload);
      if (event !== null && shouldRefreshPayloadList(event)) {
        scheduleRefresh();
      }
    })
      .then((fn) => {
        if (!mountedRef.current) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // 非 Tauri 预览环境忽略订阅失败，保留首屏与手动刷新
      });

    return () => {
      mountedRef.current = false;
      document.removeEventListener("visibilitychange", onVisibilityChange);
      unlisten?.();
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
    };
  }, [fetchOnce]);

  return { payloads, loading, refreshing, error, refresh: fetchOnce };
}
