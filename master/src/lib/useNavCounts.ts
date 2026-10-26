// 侧栏导航徽章的计数数据源。
//
// 设计要点：
// - 载荷、凭据、审计三个计数来自 teamserver 的真实 REST 接口；
// - 会话图谱徽章直接复用 useServerStatus 已经拿到的 agent 总数，不重复请求；
// - 脚本仓库只存在本机 localStorage，读本机即可，并跟随脚本变更事件刷新；
// - 待审批数来自本机审批库（ai-core），与 teamserver 连接状态无关；
// - 每 15 秒轮询一次：三个接口合计 12 次/分钟，远低于 profile 的 120 次/分钟限流；
// - 页面隐藏时暂停轮询，回到前台立即补一次；
// - 任一接口失败都保留上一次成功值，不把 0 当成真实结果。
import { useCallback, useEffect, useRef, useState } from "react";
import { apiGetJson, withTimeout } from "./apiClient";
import type { AuditPage } from "./auditTypes";
import type { ApiCredentialPage } from "./credentialTypes";
import { buildNavCounts, type NavCounts } from "./navCounts";
import { listApprovals } from "./aiApprovals";
import type { ApiPayloadSummary } from "./payloadTypes";
import { SCRIPT_CHANGED_EVENT, loadScripts } from "./scriptLibrary";
import type { ServerStatus } from "./useServerStatus";

/** 轮询间隔，单位毫秒。 */
const REFRESH_INTERVAL_MS = 15_000;

/** 本机审批库轮询间隔，单位毫秒：审批生命周期短，10 秒足够及时且读取量很小。 */
const APPROVAL_REFRESH_INTERVAL_MS = 10_000;

/** 单次请求超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 载荷列表路径：返回数组，条数即徽章数字。 */
const PAYLOADS_PATH = "/api/v1/payloads";

/** 凭据分页路径：limit=1 只取 total，不搬运正文。 */
const CREDENTIALS_PATH = "/api/v1/credentials?limit=1";

/** 审计分页路径：limit=1 只取 total，不搬运明细。 */
const AUDIT_PATH = "/api/v1/audit?limit=1";

/** 首屏快照：接口值未知，本机脚本立即读取。 */
function initialCounts(): NavCounts {
  return buildNavCounts({
    payloads: null,
    credentials: null,
    audit: null,
    agentsTotal: 0,
    scripts: loadScripts().length,
    approvals: null,
  });
}

/**
 * 侧栏徽章数据源 hook。
 *
 * @param status useServerStatus 的当前快照；只在已连接时发请求
 * @returns 合并后的计数快照
 */
export function useNavCounts(status: ServerStatus): NavCounts {
  const [counts, setCounts] = useState<NavCounts>(initialCounts);
  // 组件卸载后禁止再写 state
  const mountedRef = useRef(true);
  // 防止轮询与手动补拉叠在一起发出重复请求
  const inFlightRef = useRef(false);

  /** 拉取三个分页/列表接口，任一失败只影响自身字段。 */
  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    try {
      const [payloadResult, credentialResult, auditResult] = await Promise.allSettled([
        withTimeout(apiGetJson<ApiPayloadSummary[]>(PAYLOADS_PATH), REQUEST_TIMEOUT_MS),
        withTimeout(apiGetJson<ApiCredentialPage>(CREDENTIALS_PATH), REQUEST_TIMEOUT_MS),
        withTimeout(apiGetJson<AuditPage>(AUDIT_PATH), REQUEST_TIMEOUT_MS),
      ]);
      if (!mountedRef.current) return;
      setCounts((previous) => {
        // 载荷接口必须返回数组；异常返回视为本次失败，保留旧值
        const payloads =
          payloadResult.status === "fulfilled" && Array.isArray(payloadResult.value)
            ? payloadResult.value.length
            : previous.payload;
        const credentials =
          credentialResult.status === "fulfilled" &&
          typeof credentialResult.value.total === "number"
            ? credentialResult.value.total
            : previous.credential;
        const audit =
          auditResult.status === "fulfilled" && typeof auditResult.value.total === "number"
            ? auditResult.value.total
            : previous.audit;
        return { ...previous, payload: payloads, credential: credentials, audit: audit };
      });
    } finally {
      inFlightRef.current = false;
    }
  }, []);

  // 脚本仓库在本机变化时立即更新徽章；storage 事件覆盖多窗口场景
  useEffect(() => {
    const sync = () => {
      setCounts((previous) => ({ ...previous, scripts: loadScripts().length }));
    };
    window.addEventListener(SCRIPT_CHANGED_EVENT, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(SCRIPT_CHANGED_EVENT, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);

  // agent 总数来自健康检查；不额外请求，只同步到徽章快照
  useEffect(() => {
    setCounts((previous) =>
      previous.graph === status.agentsTotal
        ? previous
        : { ...previous, graph: status.agentsTotal },
    );
  }, [status.agentsTotal]);

  // 轮询：只在已连接时运行，页面隐藏时暂停
  useEffect(() => {
    mountedRef.current = true;
    if (status.connected !== true) {
      return () => {
        mountedRef.current = false;
      };
    }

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
  }, [fetchOnce, status.connected]);

  // 待审批数量来自本机审批库，未连接 teamserver 时也要显示徽标，
  // 因此单独轮询，不挂在 teamserver 的连接状态开关上。
  useEffect(() => {
    let alive = true;
    const refresh = async () => {
      try {
        const result = await listApprovals();
        if (!alive) return;
        const pending = result.items.filter((item) => item.status === "pending").length;
        setCounts((previous) =>
          previous.approval === pending ? previous : { ...previous, approval: pending },
        );
      } catch {
        // 读取失败（如浏览器调试环境没有 Tauri）保留旧值，不把 0 当成真实结果
      }
    };
    void refresh();
    const timer = setInterval(() => void refresh(), APPROVAL_REFRESH_INTERVAL_MS);
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      alive = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, []);

  return counts;
}