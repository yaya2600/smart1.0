// 远程目标（SSH / RDP）TCP 端口延迟探测 hook：总览页可见且未被工作台遮盖时定时刷新。
import { useEffect, useRef, useState } from "react";
import { remoteApi, type TargetPingResult } from "../../lib/remoteApi";

/** 延迟刷新间隔（毫秒）：30 秒一轮，兼顾实时性与极低网络开销。 */
const PING_INTERVAL_MS = 30_000;

/**
 * 探测所有已保存 SSH / RDP 目标的 TCP 往返延迟。
 * @param enabled 仅在总览页可见且无目标为空时运行
 * @param targetCount 远程目标数量变化时补测一次
 */
export function useRemotePings(
  enabled: boolean,
  targetCount: number,
): Record<number, TargetPingResult> {
  const [pings, setPings] = useState<Record<number, TargetPingResult>>({});
  const inFlightRef = useRef(false);

  useEffect(() => {
    if (!enabled || targetCount === 0) return;
    let cancelled = false;

    const run = () => {
      if (cancelled || inFlightRef.current || document.visibilityState !== "visible") return;
      inFlightRef.current = true;
      void remoteApi
        .pingTargets()
        .then((list) => {
          if (cancelled || !Array.isArray(list)) return;
          const next: Record<number, TargetPingResult> = {};
          for (const item of list) {
            next[item.targetId] = item;
          }
          setPings(next);
        })
        .catch(() => {
          // 非 Tauri 预览环境或探测失败静默忽略，表格保留原状态或 —
        })
        .finally(() => {
          inFlightRef.current = false;
        });
    };

    run();
    const timer = window.setInterval(run, PING_INTERVAL_MS);
    const onVis = () => {
      if (document.visibilityState === "visible") run();
    };
    document.addEventListener("visibilitychange", onVis);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [enabled, targetCount]);

  return pings;
}
