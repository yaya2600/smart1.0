// 输出游标与条目合并的纯函数。
//
// 交互终端与脚本仓库共用同一套「按游标增量拉取」模型：
// teamserver 返回的条目 id 单调递增，界面只保留尾部一段。
// 抽成纯函数的原因：合并与推进规则容易写错（重复追加、游标回退），
// 在 node 里可以直接单测，不必启动 React 或 Tauri。
import type { AgentOutputEntry } from "./agentTypes";

/** 本地保留的最大输出条数。超过后丢弃最旧的一段，避免长时间挂机内存膨胀。 */
export const OUTPUT_ENTRY_LIMIT = 500;

/**
 * 根据一批新条目推进游标。
 *
 * 只允许前进，不允许回退：服务端偶发乱序或重放时，回退会导致下一轮
 * 重复拉取已经展示过的历史。
 *
 * @param current 当前游标；undefined 表示还没有拉取过
 * @param entries 本批返回的条目
 * @returns 新的游标；本批为空时原样返回
 */
export function nextCursor(
  current: number | undefined,
  entries: AgentOutputEntry[],
): number | undefined {
  let cursor = current;
  for (const entry of entries) {
    if (cursor === undefined || entry.id > cursor) {
      cursor = entry.id;
    }
  }
  return cursor;
}

/**
 * 把新条目合并到已有输出。
 *
 * 去重键用条目 id：轮询请求重试或页面切回前台时，服务端可能返回
 * 与本地重叠的边界条目，直接 concat 会出现重复行。
 *
 * @param previous 已展示的条目（按到达顺序）
 * @param incoming 本轮新增条目
 * @param limit 本地保留上限，默认 OUTPUT_ENTRY_LIMIT
 * @returns 合并后的新数组；永远不修改入参
 */
export function mergeOutputEntries(
  previous: AgentOutputEntry[],
  incoming: AgentOutputEntry[],
  limit: number = OUTPUT_ENTRY_LIMIT,
): AgentOutputEntry[] {
  if (incoming.length === 0) return previous;
  const seen = new Set(previous.map((entry) => entry.id));
  const merged = previous.slice();
  for (const entry of incoming) {
    if (seen.has(entry.id)) continue;
    seen.add(entry.id);
    merged.push(entry);
  }
  if (merged.length <= limit) return merged;
  return merged.slice(merged.length - limit);
}