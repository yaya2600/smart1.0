/**
 * Agent 交互终端的事件匹配纯函数（WP-1.3）。
 *
 * 把 `agent:event` 载荷过滤逻辑从 React hook 抽出来，便于 `node --test` 直接覆盖
 * 大小写、`0x` 前缀、多 agent 隔离与非回执事件过滤。
 */

/** 归一化 agent 短 id：去空白、剥可选 `0x` 前缀、转小写，与 Rust 侧 hex 解析口径一致。 */
export function normalizeAgentIdKey(raw: string): string {
  const trimmed = raw.trim().toLowerCase();
  return trimmed.startsWith("0x") ? trimmed.slice(2) : trimmed;
}

/**
 * 判断一条 `agent:event` 载荷是否属于目标 agent 的输出回执。
 *
 * 后端 `events.rs` 会把 `AgentResponse` 拍平到顶层 `{ type: "AgentResponse", demon_id, ... }`；
 * 只有命中当前 `agentId` 的回执才需要触发终端增量拉取，避免其他 agent 的日志引起无关刷新。
 */
export function matchesAgentOutputEvent(payload: unknown, agentId: string): boolean {
  const target = normalizeAgentIdKey(agentId);
  if (target === "" || payload === null || typeof payload !== "object") return false;
  const record = payload as Record<string, unknown>;
  if (record.type !== "AgentResponse") return false;
  if (typeof record.demon_id !== "string") return false;
  return normalizeAgentIdKey(record.demon_id) === target;
}
