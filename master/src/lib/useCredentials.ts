//! 凭证数据源 hook：从 teamserver 拉取真实凭证列表。
//!
//! 行为约定：
//! - 筛选条件或分页变化时立即重新拉取；
//! - 之后按 REFRESH_INTERVAL_MS 周期刷新当前页；
//! - 拉取失败时保留上一次成功的数据，只把 error 暴露给界面提示；
//! - 页面隐藏时暂停轮询，回到前台立即补一次；
//! - 用递增序号丢弃过期响应，避免快速改筛选时旧结果覆盖新结果。
import { useCallback, useEffect, useRef, useState } from "react";
import { fetchCredentials } from "./credentialActions";
import type { ApiCredentialPage, ApiCredentialSummary } from "./credentialTypes";

/** 轮询间隔，单位毫秒。凭证捕获不频繁，8 秒足够且不会压垮 teamserver。 */
const REFRESH_INTERVAL_MS = 8_000;

/** 查询条件：名称/操作员筛选与分页。 */
export interface UseCredentialsOptions {
  /** 名称模糊匹配；空字符串表示不筛选 */
  name: string;
  /** 操作员模糊匹配；空字符串表示不筛选 */
  operator: string;
  /** 每页条数 */
  limit: number;
  /** 跳过的条数 */
  offset: number;
}

/** hook 返回值。 */
export interface UseCredentialsResult {
  /** 当前页数据；从未成功时为 null */
  page: ApiCredentialPage | null;
  /** 当前页记录，等价于 page.items，便于组件直接解构 */
  items: ApiCredentialSummary[];
  /** 符合筛选条件的总条数；从未成功时为 0 */
  total: number;
  /** 首屏或切换筛选后是否仍在加载 */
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

/** 凭证数据源 hook。 */
export function useCredentials(options: UseCredentialsOptions): UseCredentialsResult {
  const { name, operator, limit, offset } = options;
  const [page, setPage] = useState<ApiCredentialPage | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastUpdated, setLastUpdated] = useState<number | null>(null);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 请求序号：只有最新一次请求允许写 state
  const sequenceRef = useRef(0);

  const fetchOnce = useCallback(async () => {
    const sequence = ++sequenceRef.current;
    setRefreshing(true);
    try {
      const result = await fetchCredentials({ name, operator, limit, offset });
      if (!mountedRef.current || sequence !== sequenceRef.current) return;
      setPage(result);
      setError(null);
      setLastUpdated(Date.now());
    } catch (err) {
      if (!mountedRef.current || sequence !== sequenceRef.current) return;
      const message = err instanceof Error ? err.message : String(err);
      setError(message);
    } finally {
      if (mountedRef.current && sequence === sequenceRef.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [name, operator, limit, offset]);

  useEffect(() => {
    mountedRef.current = true;
    let timer: ReturnType<typeof setInterval> | undefined;

    // 条件变化后旧数据不再可信：先清空，避免把上一组筛选结果显示成当前结果。
    setPage(null);
    setLoading(true);
    setError(null);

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
    page,
    items: page?.items ?? [],
    total: page?.total ?? 0,
    loading,
    refreshing,
    error,
    lastUpdated,
    refresh: fetchOnce,
  };
}