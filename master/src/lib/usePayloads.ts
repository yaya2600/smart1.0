// 载荷列表数据源 hook：从本机 Core 拉取已构建载荷（零后台轮询）。
//
// 载荷列表只在构建完成或删除时变更（操作方会显式调用 refresh()），
// 因此只需首屏拉取 + 回到前台补拉一次，彻底消除 10s 定时轮询空转。
import { useCallback, useEffect, useRef, useState } from "react";
import { listPayloads } from "./payloadActions";
import type { ApiPayloadSummary } from "./payloadTypes";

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

  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) return;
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
      }
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void fetchOnce();
      }
    };

    void fetchOnce();
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      mountedRef.current = false;
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  return { payloads, loading, refreshing, error, refresh: fetchOnce };
}
