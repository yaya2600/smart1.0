// Agent 卡片缩略图主动抓取：下发带 `__card_thumbnail__` 标记的 2510 截图任务，
// 后端会直接压缩写入 `ts_settings["remote.thumb.agent://<id>"]` 且不落 `ts_loot`，
// 避免卡片 300 秒自动刷新污染「抓取结果」表。
// 抓取完成的判定以后端广播的 `MiscType: "thumbnail"` 事件为准，不再靠轮询比对
// 新旧图片字节（静止/锁屏桌面两次截图字节相同，轮询会一直等到超时）。
// 同一 agent 并发请求复用进行中的 Promise，避免重复下发 2510。
import { taskAgent } from "./agentApi";
import { SNAPSHOT_POLL_INTERVAL_MS } from "./screenSnapshot";
import { agentThumbKey, loadRemoteThumbnail } from "./remoteThumbnails";
import { onAgentEvent, type Unlisten } from "./events";
import { normalizeAgentIdKey } from "./terminalEventMatch";

/** 与后端 `core/src/dispatch/screenshot.rs` 约定的卡片缩略图标记命令行。 */
export const CARD_THUMBNAIL_COMMAND_LINE = "__card_thumbnail__";

/** 单次缩略图抓取等待上限：超时后回退旧图或图标，不长期占住并发槽位。 */
const CAPTURE_TIMEOUT_MS = 20_000;

/** 收到完成事件后读取缩略图的最长重试窗口：兜底设置表写入与事件广播的极短竞态。 */
const READ_RETRY_MS = 2_000;

/** 进行中的抓取任务：agentId -> Promise，用于去重。 */
const inFlight = new Map<string, Promise<string | null>>();

/** 轮询间隔等待。 */
function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 判断一条 `agent:event` 载荷是否为指定 agent 的卡片缩略图完成回执。 */
function isThumbnailEvent(payload: unknown, agentId: string): boolean {
  if (payload === null || typeof payload !== "object") return false;
  const record = payload as Record<string, unknown>;
  if (record.type !== "AgentResponse" || record.MiscType !== "thumbnail") return false;
  if (typeof record.demon_id !== "string") return false;
  return normalizeAgentIdKey(record.demon_id) === normalizeAgentIdKey(agentId);
}

/** 缩略图事件监听句柄：`wait` 在命中或超时后落定。 */
interface ThumbnailWatcher {
  /** 命中缩略图完成事件返回 true，超时返回 false。 */
  wait: Promise<boolean>;
  /** 清理监听与超时定时器。 */
  dispose: () => void;
}

/** 在发起任务前订阅缩略图完成事件，避免广播先于监听到达而漏收。 */
async function watchThumbnailEvent(agentId: string): Promise<ThumbnailWatcher> {
  let unlisten: Unlisten | undefined;
  let disposed = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let resolveHit: ((hit: boolean) => void) | undefined;
  const wait = new Promise<boolean>((resolve) => {
    resolveHit = resolve;
  });
  const finish = (hit: boolean) => {
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
    resolveHit?.(hit);
  };
  try {
    unlisten = await onAgentEvent((payload) => {
      if (isThumbnailEvent(payload, agentId)) finish(true);
    });
  } catch {
    // 非 Tauri 预览环境无事件桥：继续等待超时后返回 null。
  }
  if (disposed) {
    unlisten?.();
  } else {
    timer = setTimeout(() => finish(false), CAPTURE_TIMEOUT_MS);
  }
  return {
    wait,
    dispose: () => {
      disposed = true;
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
      unlisten?.();
    },
  };
}

/** 实际执行：订阅完成事件 → 下发 `__card_thumbnail__` 2510 → 收到事件后读取缩略图。 */
async function runCardCapture(agentId: string): Promise<string | null> {
  const key = agentThumbKey(agentId);
  const watcher = await watchThumbnailEvent(agentId);
  try {
    try {
      await taskAgent(agentId, CARD_THUMBNAIL_COMMAND_LINE, "screenshot");
    } catch {
      return null;
    }
    if (!(await watcher.wait)) return null;
    const deadline = Date.now() + READ_RETRY_MS;
    for (;;) {
      const next = await loadRemoteThumbnail(key);
      if (next) return next;
      if (Date.now() >= deadline) break;
      await sleep(SNAPSHOT_POLL_INTERVAL_MS);
    }
    return null;
  } finally {
    watcher.dispose();
  }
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
