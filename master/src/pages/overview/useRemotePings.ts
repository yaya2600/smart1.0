// 远程目标（SSH / RDP）TCP 端口延迟探测 hook：总览页可见且未被工作台遮盖时定时刷新。
import { useEffect, useState } from "react";
import { remoteApi, type RemoteTarget, type TargetPingResult } from "../../lib/remoteApi";

/** 延迟刷新间隔（毫秒）：30 秒一轮，兼顾实时性与极低网络开销。 */
const PING_INTERVAL_MS = 30_000;

/** 目标列表签名：id / 协议 / 地址 / 端口任一变化都算新目标集合，需要立即重测。 */
function targetsSignature(targets: readonly RemoteTarget[]): string {
  return targets.map((target) => `${target.id}:${target.protocol}:${target.host}:${target.port}`).join("|");
}

/**
 * 探测所有已保存 SSH / RDP 目标的 TCP 往返延迟。
 * @param enabled 仅在总览页可见且无目标为空时运行
 * @param targets 远程目标列表；集合或地址变化时立即补测
 */
export function useRemotePings(
  enabled: boolean,
  targets: readonly RemoteTarget[],
): Record<number, TargetPingResult> {
  const [pings, setPings] = useState<Record<number, TargetPingResult>>({});
  const signature = targetsSignature(targets);

  useEffect(() => {
    if (!enabled || signature === "") {
      setPings((previous) => (Object.keys(previous).length === 0 ? previous : {}));
      return;
    }
    let cancelled = false;
    let inFlight = false;

    const run = () => {
      if (cancelled || inFlight || document.visibilityState !== "visible") return;
      inFlight = true;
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
          inFlight = false;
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
  }, [enabled, signature]);

  return pings;
}
