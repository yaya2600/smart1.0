/**
 * AI 工具轨迹跳转目标提取（WP-2.2）。
 *
 * 从 `ToolTrace` 的入参或回执 JSON 中识别出可跳转的工作台会话（SSH/RDP `sessionId` 或 Agent `agentId`），
 * 供 `ToolTrail` 渲染「切到会话」按钮并派发 `smartlink:workbench:focus` 事件。
 */
import type { ToolTrace } from "./aiRunTypes.ts";

/** 工作台跳转目标：Agent 短 id 或远程会话数字 id。 */
export type ToolJumpTarget =
  | { kind: "agent"; agentId: string }
  | { kind: "session"; sessionId: number };

/** 全局事件名：请求打开首页工作台并聚焦到指定会话。 */
export const WORKBENCH_FOCUS_EVENT = "smartlink:workbench:focus";

/** 跨路由暂存的跳转目标：用户不在 `/` 页面点击「切到会话」时，由 Overview 挂载后消费一次。 */
let pendingJumpTarget: ToolJumpTarget | null = null;

/** 派发跳转请求；若当前不在首页则同时暂存，等路由切回首页后由工作台消费。 */
export function requestWorkbenchJump(target: ToolJumpTarget): void {
  pendingJumpTarget = target;
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent<ToolJumpTarget>(WORKBENCH_FOCUS_EVENT, { detail: target }));
  }
}

/** 取出并清空暂存的跳转目标；无暂存返回 null。 */
export function consumePendingWorkbenchJump(): ToolJumpTarget | null {
  const next = pendingJumpTarget;
  pendingJumpTarget = null;
  return next;
}

/** 尝试把对象或 JSON 字符串解成键值映射，失败返回 null。 */
function asRecord(value: unknown): Record<string, unknown> | null {
  if (value !== null && typeof value === "object" && !Array.isArray(value)) {
    return value as Record<string, unknown>;
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed.startsWith("{")) return null;
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

/** 读取正整数会话号。 */
function readPositiveInt(record: Record<string, unknown>, keys: readonly string[]): number | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "number" && Number.isInteger(value) && value > 0) return value;
    if (typeof value === "string" && /^\d+$/.test(value.trim())) {
      const parsed = Number.parseInt(value.trim(), 10);
      if (Number.isInteger(parsed) && parsed > 0) return parsed;
    }
  }
  return null;
}

/** 读取非空 agent id。 */
function readNonEmptyString(record: Record<string, unknown>, keys: readonly string[]): string | null {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === "string" && value.trim() !== "") return value.trim();
  }
  return null;
}

/**
 * 从一条工具调用记录中提取可跳转的会话标识。
 *
 * 优先看回执 `content`（例如 `remote_ssh_open` / `remote_rdp_open` 只在回执里产出 `sessionId`），
 * 再看入参 `input`（例如 `agent_exec` / `remote_ssh_write` 在入参里带 `agentId` / `sessionId`）。
 */
export function extractToolSessionTarget(
  tool: Pick<ToolTrace, "name" | "input" | "content">,
): ToolJumpTarget | null {
  const sources = [asRecord(tool.content), asRecord(tool.input)];
  for (const source of sources) {
    if (source === null) continue;
    const sessionId = readPositiveInt(source, ["sessionId", "session_id"]);
    if (sessionId !== null) return { kind: "session", sessionId };
  }
  for (const source of sources) {
    if (source === null) continue;
    const agentId = readNonEmptyString(source, ["agentId", "agent_id", "demonId", "demon_id"]);
    if (agentId !== null) return { kind: "agent", agentId };
  }
  return null;
}
