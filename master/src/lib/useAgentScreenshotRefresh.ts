// 后台 Agent 截图刷新：在线图形 Agent 每 300 秒主动请求一次最新截图并持久化到 loot，
// 无论当前是列表视图、卡片视图还是其它页面，连接中的 agent 都会保持截图新鲜。
import { useEffect } from "react";
import { captureAgentScreenshot } from "./agentScreenshots";
import { agentList } from "./commands";
import { REMOTE_THUMB_REFRESH_MS } from "./remoteThumbnails";
import { toSessionRecordsFromTriples } from "./sessionMapper";
import type { SessionRecord } from "./sessionTypes";

/** 每次刷新最多并行截图的 agent 数：避免同时下发过多 2510。 */
const MAX_CONCURRENT_CAPTURES = 3;
/** 应用启动后首次后台刷新延迟：等会话列表稳定再截图，避免启动瞬间抢占。 */
const FIRST_RUN_DELAY_MS = 5_000;

/** 是否属于没有图形桌面截图的 Linux/Phantom 会话。 */
function isLinuxSession(session: SessionRecord): boolean {
  return session.agent === "Phantom" || /linux|ubuntu/i.test(session.os);
}

/** 拉取当前在线 agent 并分批请求截图；失败或离线静默跳过。 */
async function refreshConnectedAgents(): Promise<void> {
  const raw = await agentList<unknown[]>();
  const sessions = toSessionRecordsFromTriples(raw);
  const targets = sessions.filter((session) => session.status === "active" && !isLinuxSession(session));
  if (targets.length === 0) return;
  let next = 0;
  const workers = Array.from({ length: Math.min(MAX_CONCURRENT_CAPTURES, targets.length) }, async () => {
    while (next < targets.length) {
      const session = targets[next];
      next += 1;
      if (!session) continue;
      try {
        await captureAgentScreenshot(session.id);
      } catch {
        // 单台失败不影响其它 agent
      }
    }
  });
  await Promise.all(workers);
}

/**
 * 启动后台截图刷新循环。
 * @param enabled 是否启用（应用存活期常开）
 */
export function useAgentScreenshotRefresh(enabled = true): void {
  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    const run = () => {
      if (cancelled) return;
      void refreshConnectedAgents().catch(() => {
        // 读取 agent_list 失败（如尚未就绪）时下次周期再试
      });
    };
    const first = setTimeout(run, FIRST_RUN_DELAY_MS);
    const timer = setInterval(run, REMOTE_THUMB_REFRESH_MS);
    return () => {
      cancelled = true;
      clearTimeout(first);
      clearInterval(timer);
    };
  }, [enabled]);
}
