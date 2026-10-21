//! 操作员数据源 hook：同时读取真实操作员列表与 profile 内置账号名单。
//!
//! 行为约定：
//! - 首次挂载立即拉取，之后按 REFRESH_INTERVAL_MS 周期刷新；
//! - 列表接口失败时保留上一次成功的数据，只把 error 暴露给界面提示；
//! - profile 接口失败不阻断列表，内置账号标记沿用上一次成功结果；
//! - 页面隐藏时暂停轮询，回到前台立即补一次。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, withTimeout } from "./apiClient";
import { fetchProfileOperatorNames } from "./operatorActions";
import type { ApiOperatorSummary } from "./operatorTypes";

/** 轮询间隔，单位毫秒。操作员在线状态变化不频繁，8 秒足够及时。 */
const REFRESH_INTERVAL_MS = 8_000;

/** 单次列表请求超时，单位毫秒。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 操作员列表接口路径。 */
const OPERATORS_PATH = "/api/v1/operators";

/** hook 返回值：数据、状态与本地增量更新方法。 */
export interface UseOperatorsResult {
  /** 当前展示的操作员列表 */
  operators: ApiOperatorSummary[];
  /** 配置文件内置账号的用户名集合；这些账号不可改角色/删除 */
  profileNames: Set<string>;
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
  upsertOperator: (operator: ApiOperatorSummary) => void;
  /** 删除成功后立即从列表移除，避免等待下一轮轮询 */
  removeOperator: (username: string) => void;
  /** 强制下线成功后立即把该账号标记为离线 */
  markOperatorOffline: (username: string) => void;
}

/** 操作员数据源 hook。 */
export function useOperators(): UseOperatorsResult {
  const [operators, setOperators] = useState<ApiOperatorSummary[]>([]);
  const [profileNames, setProfileNames] = useState<Set<string>>(new Set());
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
      // 两个请求并行：列表失败必须报错，profile 失败只影响“内置账号”标记。
      const [list, profile] = await Promise.all([
        withTimeout(apiGetJson<ApiOperatorSummary[]>(OPERATORS_PATH), REQUEST_TIMEOUT_MS),
        fetchProfileOperatorNames().catch(() => null),
      ]);
      if (!Array.isArray(list)) {
        throw new Error("操作员接口返回格式异常：期望数组");
      }
      if (!mountedRef.current) return;
      setOperators(list);
      if (profile !== null) {
        setProfileNames(profile);
      }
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
  const upsertOperator = useCallback((operator: ApiOperatorSummary) => {
    setOperators((previous) => {
      const index = previous.findIndex((item) => item.username === operator.username);
      if (index === -1) return [...previous, operator];
      const next = [...previous];
      next[index] = operator;
      return next;
    });
    setLastUpdated(Date.now());
  }, []);

  // 删除接口返回 204，没有响应体；按用户名移除即可反映真实结果。
  const removeOperator = useCallback((username: string) => {
    setOperators((previous) => previous.filter((item) => item.username !== username));
    setLastUpdated(Date.now());
  }, []);

  // 强制下线返回的是撤销数量，不包含最新在线状态；这里先乐观置为离线。
  const markOperatorOffline = useCallback((username: string) => {
    setOperators((previous) =>
      previous.map((item) =>
        item.username === username ? { ...item, online: false } : item,
      ),
    );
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
    operators,
    profileNames,
    loading,
    refreshing,
    error,
    lastUpdated,
    refresh: fetchOnce,
    upsertOperator,
    removeOperator,
    markOperatorOffline,
  };
}
