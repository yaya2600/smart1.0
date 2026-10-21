//! 审计数据源 hook：审计日志与会话活动共用同一套分页轮询逻辑。
//!
//! 行为约定：
//! - 查询条件变化时立即重新拉取，并清空旧数据，避免筛选结果串台；
//! - 之后按 REFRESH_INTERVAL_MS 周期刷新当前页；
//! - 拉取失败时保留上一次成功的数据，只把 error 暴露给界面提示；
//! - 页面隐藏时暂停轮询，回到前台立即补一次；
//! - 用递增序号丢弃过期响应，避免快速改筛选时旧结果覆盖新结果；
//! - 非当前页签通过 enabled=false 停止轮询，切回时立即补一次。
import { useCallback, useEffect, useRef, useState } from "react";
import { fetchAudit, fetchSessionActivity } from "./auditActions";
import type {
  AuditQuery,
  AuditRecord,
  SessionActivityQuery,
  SessionActivityRecord,
} from "./auditTypes";

/** 轮询间隔，单位毫秒。审计写入不频繁，8 秒足够且不会压垮 teamserver。 */
const REFRESH_INTERVAL_MS = 8_000;

/** 两个分页接口共有的响应形状。 */
interface PagedResponse<T> {
  /** 符合筛选条件的总条数 */
  total: number;
  /** 本页请求的条数上限 */
  limit: number;
  /** 本页跳过的条数 */
  offset: number;
  /** 当前页记录 */
  items: T[];
}

/** 通用分页数据源返回值。 */
export interface UseAuditFeedResult<T> {
  /** 当前页数据；从未成功时为 null */
  page: PagedResponse<T> | null;
  /** 当前页记录，等价于 page.items */
  items: T[];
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

/**
 * 通用分页轮询 hook。
 *
 * @param query 查询条件；调用方必须用 useMemo 保持引用稳定
 * @param load 加载函数；必须是模块级函数或稳定引用
 * @param enabled 是否启用；false 时保留旧数据但不发请求
 */
function usePagedFeed<T, Q>(
  query: Q,
  load: (query: Q) => Promise<PagedResponse<T>>,
  enabled: boolean,
): UseAuditFeedResult<T> {
  const [page, setPage] = useState<PagedResponse<T> | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastUpdated, setLastUpdated] = useState<number | null>(null);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 请求序号：只有最新一次请求允许写 state
  const sequenceRef = useRef(0);

  const fetchOnce = useCallback(async () => {
    if (!enabled) return;
    const sequence = ++sequenceRef.current;
    setRefreshing(true);
    try {
      const result = await load(query);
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
  }, [enabled, load, query]);

  useEffect(() => {
    mountedRef.current = true;
    if (!enabled) {
      // 非当前页签不轮询；保留上次成功数据，切回时再刷新。
      setLoading(false);
      return () => {
        mountedRef.current = false;
      };
    }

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
  }, [enabled, fetchOnce]);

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

/**
 * 审计日志数据源。
 *
 * @param query 执行主体/动作/结果筛选与分页
 * @param enabled 是否为当前页签
 */
export function useAuditLog(
  query: AuditQuery,
  enabled: boolean,
): UseAuditFeedResult<AuditRecord> {
  return usePagedFeed<AuditRecord, AuditQuery>(query, fetchAudit, enabled);
}

/**
 * 会话活动数据源。
 *
 * @param query 操作员/活动筛选与分页
 * @param enabled 是否为当前页签
 */
export function useSessionActivity(
  query: SessionActivityQuery,
  enabled: boolean,
): UseAuditFeedResult<SessionActivityRecord> {
  return usePagedFeed<SessionActivityRecord, SessionActivityQuery>(
    query,
    fetchSessionActivity,
    enabled,
  );
}