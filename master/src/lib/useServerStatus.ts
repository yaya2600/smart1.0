//! 进程运行状态数据源：经 Tauri 直调通道读取进程自检快照，
//! 只给导航徽章提供真实数字。
//!
//! 行为约定：
//! - 首次挂载立即探测一次，之后按 REFRESH_INTERVAL_MS 周期刷新；
//! - dispatch 层 `status` 命令是连接判定的唯一依据：成功即健康，失败即异常；
//! - 页面隐藏时暂停轮询，回到前台立即补一次，避免后台无谓请求。
import { useCallback, useEffect, useRef, useState } from "react";
import { serverHealth, withTimeout } from "./commands";
import { onAgentEvent, type Unlisten } from "./events";
import type { ApiHealth, ApiSubsystemError } from "./sessionMapper";

/** 事件驱动刷新防抖窗口，单位毫秒。 */
const EVENT_DEBOUNCE_MS = 500;

/** 健康快照低频对账间隔，单位毫秒（实时变化由 `agent:event` 立即触发）。 */
const REFRESH_INTERVAL_MS = 30_000;

/** 单次请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

/**
 * 连续失败达到该次数才标记为异常。
 *
 * 为什么不是 1：VPS 只有 2 核，编译、SQLite 热备份、审计清理都会让单次
 * 健康检查短暂超过 8 秒。旧逻辑一次超时就翻红，用户感知成「频繁掉线」，
 * 而实测 ping 始终 20ms、零丢包。连续两次失败约等于 16 秒静默，
 * 真断网时仍能及时反映，同时吸收掉服务端瞬时抖动。
 */
const OFFLINE_AFTER_FAILURES = 2;

/** 界面直接消费的服务端状态快照。 */
export interface ServerStatus {
  /** 连接状态：null=尚未探测，true=健康检查成功，false=最近一次探测失败 */
  connected: boolean | null;
  /** 活跃 agent 数（最近心跳未超时） */
  agentsActive: number;
  /** agent 总数（活跃 + 已超时） */
  agentsTotal: number;
  /** 运行中的监听器数 */
  listenersRunning: number;
  /** 监听器总数（运行 + 停止） */
  listenersTotal: number;
  /** 进程运行时长，单位秒 */
  uptimeSecs: number;
  /** 数据库健康状态文案，正常为 ok */
  database: string;
  /** 健康检查汇总状态：ok / degraded；未探测成功时为空串 */
  healthStatus: string;
  /** 健康快照里采集失败的子系统；全部正常时为空数组 */
  subsystemErrors: ApiSubsystemError[];
  /** 屏幕流 UDP 通告端口；null 表示未通告 */
  screenUdpPort: number | null;
  /** 屏幕流 UDP 通告主机；null 表示未通告 */
  screenUdpHost: string | null;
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

/** 首屏默认值：全部为 0 / null，界面在首次探测返回前显示空值。 */
const INITIAL_STATUS: ServerStatus = {
  connected: null,
  agentsActive: 0,
  agentsTotal: 0,
  listenersRunning: 0,
  listenersTotal: 0,
  uptimeSecs: 0,
  database: "",
  healthStatus: "",
  subsystemErrors: [],
  screenUdpPort: null,
  screenUdpHost: null,
  error: null,
};

/** 服务端状态 hook。 */
export function useServerStatus(): ServerStatusHandle {
  const [status, setStatus] = useState<ServerStatus>(INITIAL_STATUS);
  // 组件卸载后禁止再写 state，避免 React 警告与无意义重渲染
  const mountedRef = useRef(true);
  // 连续失败次数：达到 OFFLINE_AFTER_FAILURES 才把状态标记为异常
  const failureStreakRef = useRef(0);
  // 防重入：手动 refresh 与 8 秒定时轮询可能重叠，叠加请求会放大服务端压力
  const inFlightRef = useRef(false);

  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    // 直调本机 Rust 进程，全链路都是进程内调度
    try {
      const health = await withTimeout(serverHealth<ApiHealth>(), REQUEST_TIMEOUT_MS);
      if (!mountedRef.current) return;
      // 一次成功即可清零：抖动过后不该继续累计历史失败
      failureStreakRef.current = 0;
      setStatus((prev) => ({
        ...prev,
        connected: true,
        agentsActive: health.agents.active,
        agentsTotal: health.agents.total,
        listenersRunning: health.listeners.running,
        listenersTotal: health.listeners.running + health.listeners.stopped,
        uptimeSecs: health.uptime_secs,
        database: health.database,
        healthStatus: health.status,
        subsystemErrors: health.subsystem_errors ?? [],
        // 屏幕流 UDP 端点：老版本服务端不返回该字段，缺失即回落 null（保持单字节旧载荷）
        screenUdpPort: health.screen_udp_port ?? null,
        screenUdpHost: health.screen_udp_host ?? null,
        error: null,
      }));

      // 监听器总数/运行数已由 status 快照的 listeners.running + stopped 给出，
      // 这里不再重复请求 /listeners：每轮少一次往返。
    } catch (err) {
      if (!mountedRef.current) return;
      failureStreakRef.current += 1;
      if (failureStreakRef.current < OFFLINE_AFTER_FAILURES) {
        // 首次失败按瞬时抖动处理：保留上一轮的健康快照，
        // 也不写 error，避免界面闪一下红色告警后下一轮又恢复。
        return;
      }
      const message = err instanceof Error ? err.message : String(err);
      // 连续失败才标记异常
      setStatus((prev) => ({ ...prev, connected: false, error: message }));
    } finally {
      // 无论成功、失败还是提前 return，都要释放重入锁
      inFlightRef.current = false;
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    let timer: ReturnType<typeof setInterval> | undefined;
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

    const startReconcile = () => {
      if (timer !== undefined) return;
      timer = setInterval(() => {
        void fetchOnce();
      }, REFRESH_INTERVAL_MS);
    };

    const stopReconcile = () => {
      if (timer === undefined) return;
      clearInterval(timer);
      timer = undefined;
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
      stopReconcile();
      if (debounceTimer !== undefined) clearTimeout(debounceTimer);
      unlisten?.();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [fetchOnce]);

  // 手动刷新复用同一份 fetchOnce，保证与轮询完全相同的判定逻辑
  const refresh = useCallback(() => {
    void fetchOnce();
  }, [fetchOnce]);

  return { ...status, refresh };
}
