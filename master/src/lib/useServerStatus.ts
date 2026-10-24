//! 服务端运行状态数据源：汇总 teamserver 的三个只读接口，
//! 给侧栏信息卡、导航徽章与底部状态栏提供真实数字。
//!
//! 行为约定：
//! - 首次挂载立即探测一次，之后按 REFRESH_INTERVAL_MS 周期刷新；
//! - `/api/v1/health` 是连接判定的唯一依据：成功即「已连接」，失败即「未连接」；
//! - `/api/v1/listeners`、`/api/v1/operators` 失败不影响连接判定，只保留上一次成功值；
//! - 页面隐藏时暂停轮询，回到前台立即补一次，避免后台无谓请求。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, withTimeout } from "./apiClient";
import type { ApiHealth, ApiPluginHealth, ApiSubsystemError } from "./sessionMapper";
import type { ApiListenerSummary } from "./listenerTypes";

/** 轮询间隔，单位毫秒。取 8000：三个接口合计约 22 次/分钟，远低于 profile 的 120 次/分钟限流。 */
const REFRESH_INTERVAL_MS = 8_000;

/** 单次请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 健康检查路径：连接判定与 agent/监听器计数的主来源。 */
const HEALTH_PATH = "/api/v1/health";

/** 监听器列表路径：用于徽章里的监听器总数与运行数。 */
const LISTENERS_PATH = "/api/v1/listeners";

/** 操作员列表路径：用于操作人员徽章与在线人数。 */
const OPERATORS_PATH = "/api/v1/operators";

/** `GET /api/v1/listeners` 的单条记录；完整字段定义见 listenerTypes.ts。 */
export type ApiListenerInfo = ApiListenerSummary;

/** `GET /api/v1/operators` 的单条记录。 */
export interface ApiOperatorInfo {
  /** 登录名 */
  username: string;
  /** 角色：Admin / Analyst 等 */
  role: string;
  /** 当前是否在线 */
  online: boolean;
  /** 最近一次在线时刻（ISO 8601）；从未在线为 null */
  last_seen: string | null;
}

/** 界面直接消费的服务端状态快照。 */
export interface ServerStatus {
  /** 连接状态：null=尚未探测，true=健康检查成功，false=最近一次探测失败 */
  connected: boolean | null;
  /** 最近一次健康检查往返耗时，单位毫秒；未连接为 null */
  latencyMs: number | null;
  /** 活跃 agent 数（最近心跳未超时） */
  agentsActive: number;
  /** agent 总数（活跃 + 已超时） */
  agentsTotal: number;
  /** 运行中的监听器数 */
  listenersRunning: number;
  /** 监听器总数（运行 + 停止） */
  listenersTotal: number;
  /** 配置的操作员总数 */
  operatorsTotal: number;
  /** 当前在线的操作员数 */
  operatorsOnline: number;
  /** teamserver 运行时长，单位秒 */
  uptimeSecs: number;
  /** 数据库健康状态文案，正常为 ok */
  database: string;
  /** 健康检查汇总状态：ok / degraded；未探测成功时为空串 */
  healthStatus: string;
  /** 已成功加载的插件数 */
  pluginsLoaded: number;
  /** 启动时加载失败的插件数 */
  pluginsFailed: number;
  /** 因连续失败被自动禁用的插件数 */
  pluginsDisabled: number;
  /** 逐插件运行健康度；没有插件时为空数组 */
  pluginHealth: ApiPluginHealth[];
  /** 健康快照里采集失败的子系统；全部正常时为空数组 */
  subsystemErrors: ApiSubsystemError[];
  /** 最近一次探测失败原因；null 表示正常 */
  error: string | null;
}

/** 对外返回的状态句柄：在快照之上补一个手动刷新入口。 */
export interface ServerStatusHandle extends ServerStatus {
  /**
   * 立即重新探测一次。
   *
   * 用途：设置页保存新连接后立刻刷新，不必等下一个 8 秒轮询周期，
   * 否则界面会在这几秒里继续显示旧地址的成功/失败结果。
   */
  refresh: () => void;
}

/** 首屏默认值：全部为 0 / null，界面在首次探测返回前显示「连接中」。 */
const INITIAL_STATUS: ServerStatus = {
  connected: null,
  latencyMs: null,
  agentsActive: 0,
  agentsTotal: 0,
  listenersRunning: 0,
  listenersTotal: 0,
  operatorsTotal: 0,
  operatorsOnline: 0,
  uptimeSecs: 0,
  database: "",
  healthStatus: "",
  pluginsLoaded: 0,
  pluginsFailed: 0,
  pluginsDisabled: 0,
  pluginHealth: [],
  subsystemErrors: [],
  error: null,
};

/** 服务端状态 hook。 */
export function useServerStatus(): ServerStatusHandle {
  const [status, setStatus] = useState<ServerStatus>(INITIAL_STATUS);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);

  const fetchOnce = useCallback(async () => {
    // 计时只覆盖健康检查，得到的是「界面到 teamserver」的真实往返延迟
    const startedAt = performance.now();
    try {
      const health = await withTimeout(
        apiGetJson<ApiHealth>(HEALTH_PATH),
        REQUEST_TIMEOUT_MS,
      );
      const latencyMs = Math.max(1, Math.round(performance.now() - startedAt));
      if (!mountedRef.current) return;
      setStatus((prev) => ({
        ...prev,
        connected: true,
        latencyMs,
        agentsActive: health.agents.active,
        agentsTotal: health.agents.total,
        listenersRunning: health.listeners.running,
        listenersTotal: health.listeners.running + health.listeners.stopped,
        uptimeSecs: health.uptime_secs,
        database: health.database,
        healthStatus: health.status,
        pluginsLoaded: health.plugins?.loaded ?? 0,
        pluginsFailed: health.plugins?.failed ?? 0,
        pluginsDisabled: health.plugins?.disabled ?? 0,
        // 老版本服务端可能没有这两个字段：统一回落空数组，避免页面读 undefined
        pluginHealth: health.plugin_health ?? [],
        subsystemErrors: health.subsystem_errors ?? [],
        error: null,
      }));

      // 明细接口并行拉取：任一失败都不影响「已连接」判定，只保留旧值
      const [listenerResult, operatorResult] = await Promise.allSettled([
        withTimeout(apiGetJson<ApiListenerInfo[]>(LISTENERS_PATH), REQUEST_TIMEOUT_MS),
        withTimeout(apiGetJson<ApiOperatorInfo[]>(OPERATORS_PATH), REQUEST_TIMEOUT_MS),
      ]);
      if (!mountedRef.current) return;
      setStatus((prev) => {
        const next = { ...prev };
        if (listenerResult.status === "fulfilled") {
          next.listenersTotal = listenerResult.value.length;
          next.listenersRunning = listenerResult.value.filter(
            (item) => item.state?.status === "Running",
          ).length;
        }
        if (operatorResult.status === "fulfilled") {
          next.operatorsTotal = operatorResult.value.length;
          next.operatorsOnline = operatorResult.value.filter((item) => item.online).length;
        }
        return next;
      });
    } catch (err) {
      if (!mountedRef.current) return;
      const message = err instanceof Error ? err.message : String(err);
      // 连接失败时保留上一轮计数，但把延迟清空，避免状态栏显示过期的毫秒数
      setStatus((prev) => ({ ...prev, connected: false, latencyMs: null, error: message }));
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

  // 手动刷新复用同一份 fetchOnce，保证与轮询完全相同的判定逻辑
  const refresh = useCallback(() => {
    void fetchOnce();
  }, [fetchOnce]);

  return { ...status, refresh };
}
