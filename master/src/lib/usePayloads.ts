// 载荷列表数据源 hook：从 teamserver 拉取已构建载荷。
//
// 行为约定与 useListeners 一致：首屏立即拉取，之后周期刷新；
// 拉取失败保留上一次成功数据，只把 error 暴露给界面提示；
// 页面隐藏时暂停轮询，回到前台立即补一次。
import { useCallback, useEffect, useRef, useState } from "react";
import { listPayloads } from "./payloadActions";
import type { ApiPayloadSummary } from "./payloadTypes";

/** 轮询间隔，单位毫秒。载荷列表只在构建完成后变化，10 秒足够。 */
const REFRESH_INTERVAL_MS = 10_000;

export interface UsePayloadsResult {
  /** 当前展示的载荷列表 */
  payloads: ApiPayloadSummary[];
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
}

/** 载荷列表数据源 hook。 */
export function usePayloads(): UsePayloadsResult {
  const [payloads, setPayloads] = useState<ApiPayloadSummary[]>([]);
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
      const data = await listPayloads();
      if (!mountedRef.current) return;
      setPayloads(data);
      setError(null);
      setLastUpdated(Date.now());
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

  return { payloads, loading, refreshing, error, lastUpdated, refresh: fetchOnce };
}