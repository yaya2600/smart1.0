// Agent 主动截图：下发 2510 并等待 loot 出现新截图，返回图片字节。
// 截图成功后已由 Core 写入 loot（持久化），调用方只决定是否立即展示。
// 同一 agent 并发请求会复用同一个进行中的 Promise，避免卡片视图与后台刷新重复下发 2510。
import { taskAgent } from "./agentApi";
import { lootGetBytes, lootList } from "./commands";
import {
  SNAPSHOT_POLL_INTERVAL_MS,
  pickNewestNewLoot,
  type LootListItem,
} from "./screenSnapshot";

/** 单次截图等待上限：卡片/后台刷新都不应长时间占住资源。 */
const CAPTURE_TIMEOUT_MS = 20_000;

/** 进行中的截图任务：agentId -> Promise，用于去重。 */
const inFlight = new Map<string, Promise<Uint8Array | null>>();

/** 轮询间隔等待。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 实际执行：记录基线 loot id → 下发 2510 → 轮询 loot → 读取新截图字节。 */
async function runCapture(agentId: string): Promise<Uint8Array | null> {
  let baselineId = 0;
  try {
    const page = await lootList<{ items?: LootListItem[] }>({
      kind: "screenshot",
      agentId,
      limit: 1,
    });
    baselineId = page.items?.[0]?.id ?? 0;
  } catch {
    baselineId = 0;
  }
  try {
    await taskAgent(agentId, "screenshot", "screenshot");
  } catch {
    return null;
  }
  const deadline = Date.now() + CAPTURE_TIMEOUT_MS;
  while (Date.now() < deadline) {
    await sleep(SNAPSHOT_POLL_INTERVAL_MS);
    try {
      const page = await lootList<{ items?: LootListItem[] }>({
        kind: "screenshot",
        agentId,
        limit: 1,
      });
      const fresh = pickNewestNewLoot(page.items ?? [], baselineId);
      if (!fresh) continue;
      return await lootGetBytes(fresh.id);
    } catch {
      // 单次轮询失败继续等待下一次
    }
  }
  return null;
}

/**
 * 主动请求一张新截图，成功的截图已持久化到 loot。
 * @param agentId 8 位十六进制 agent 短 ID
 * @returns 截图原始字节；超时/失败返回 null
 */
export function captureAgentScreenshot(agentId: string): Promise<Uint8Array | null> {
  const existing = inFlight.get(agentId);
  if (existing) return existing;
  const task = runCapture(agentId).finally(() => {
    if (inFlight.get(agentId) === task) inFlight.delete(agentId);
  });
  inFlight.set(agentId, task);
  return task;
}
