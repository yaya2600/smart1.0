// Agent 卡片缩略图主动抓取：下发带 `__card_thumbnail__` 标记的 2510 截图任务，
// 后端会直接压缩写入 `ts_settings["remote.thumb.agent://<id>"]` 且不落 `ts_loot`，
// 避免卡片 300 秒自动刷新污染「抓取结果」表。
// 同一 agent 并发请求复用进行中的 Promise，避免重复下发 2510。
import { taskAgent } from "./agentApi";
import { SNAPSHOT_POLL_INTERVAL_MS } from "./screenSnapshot";
import { agentThumbKey, loadRemoteThumbnail } from "./remoteThumbnails";

/** 与后端 `core/src/dispatch/screenshot.rs` 约定的卡片缩略图标记命令行。 */
export const CARD_THUMBNAIL_COMMAND_LINE = "__card_thumbnail__";

/** 单次缩略图抓取等待上限：超时后回退旧图或图标，不长期占住并发槽位。 */
const CAPTURE_TIMEOUT_MS = 20_000;

/** 进行中的抓取任务：agentId -> Promise，用于去重。 */
const inFlight = new Map<string, Promise<string | null>>();

/** 轮询间隔等待。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 实际执行：读基线缩略图 → 下发 `__card_thumbnail__` 2510 → 轮询 ts_settings 缩略图。 */
async function runCardCapture(agentId: string): Promise<string | null> {
  const key = agentThumbKey(agentId);
  const previous = await loadRemoteThumbnail(key);
  try {
    await taskAgent(agentId, CARD_THUMBNAIL_COMMAND_LINE, "screenshot");
  } catch {
    return null;
  }
  const deadline = Date.now() + CAPTURE_TIMEOUT_MS;
  while (Date.now() < deadline) {
    await sleep(SNAPSHOT_POLL_INTERVAL_MS);
    const next = await loadRemoteThumbnail(key);
    if (next && next !== previous) {
      return next;
    }
  }
  return null;
}

/**
 * 为卡片视图主动抓取一张新缩略图（不写入 ts_loot）。
 * @param agentId 8 位十六进制 agent 短 ID
 * @returns JPEG data URL；超时/失败返回 null
 */
export function captureAgentCardThumbnail(agentId: string): Promise<string | null> {
  const key = agentId.trim().toLowerCase();
  const existing = inFlight.get(key);
  if (existing) return existing;
  const task = runCardCapture(agentId).finally(() => {
    if (inFlight.get(key) === task) inFlight.delete(key);
  });
  inFlight.set(key, task);
  return task;
}
