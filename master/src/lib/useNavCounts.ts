// 侧栏导航徽章的计数数据源。
//
// v2 是单进程单用户：前端没有 REST、没有 HTTP，载荷计数
// 经 Tauri `invoke` 直调 Rust 侧 `Arc<Core>`（见 `commands.ts`）。
//
// 设计要点：
// - 载荷计数来自进程内 core；
// - 脚本仓库只存在本机 localStorage，读本机即可，并跟随脚本变更事件刷新；
// - 每 15 秒轮询一次：单命令 4 次/分钟，开销只在本进程内；
// - 页面隐藏时暂停轮询，回到前台立即补一次；
// - 任一命令失败都保留上一次成功值，不把 0 当成真实结果。
import { useCallback, useEffect, useRef, useState } from "react";
import { payloadList, withTimeout } from "./commands.ts";
import { buildNavCounts, type NavCounts } from "./navCounts.ts";
import { SCRIPT_CHANGED_EVENT, loadScripts } from "./scriptLibrary.ts";
import type { ServerStatus } from "./useServerStatus.ts";

/** 轮询间隔，单位毫秒。 */
const REFRESH_INTERVAL_MS = 15_000;

/** 单次命令超时，单位毫秒。与 Rust 侧 10 秒上限留出余量。 */
const REQUEST_TIMEOUT_MS = 8_000;

/** 首屏快照：命令值未知，本机脚本立即读取。 */
function initialCounts(): NavCounts {
  return buildNavCounts({
    payloads: null,
    scripts: loadScripts().length,
  });
}

/**
 * 侧栏徽章数据源 hook。
 *
 * @param status useServerStatus 的当前快照；只在已连接时发命令
 * @returns 合并后的计数快照
 */
export function useNavCounts(status: ServerStatus): NavCounts {
  const [counts, setCounts] = useState<NavCounts>(initialCounts);
  // 组件卸载后禁止再写 state
  const mountedRef = useRef(true);
  // 防止轮询与手动补拉叠在一起发出重复命令
  const inFlightRef = useRef(false);

  /** 拉取载荷计数；失败时保留旧值。 */
  const fetchOnce = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    try {
      const results = await Promise.allSettled([
        withTimeout(payloadList(), REQUEST_TIMEOUT_MS),
      ]);
      const payloadResult = results[0];
      if (!mountedRef.current) return;
      setCounts((previous) => {
        // `payload_list` 返回裸数组；异常返回视为本次失败，保留旧值
        const payloads =
          payloadResult.status === "fulfilled" && Array.isArray(payloadResult.value)
            ? payloadResult.value.length
            : previous.payload;
        return {
          ...previous,
          payload: payloads,
        };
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

  return counts;
}
