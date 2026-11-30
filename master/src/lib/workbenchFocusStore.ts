/**
 * 统一工作台当前焦点状态仓库（WP-2.1）。
 *
 * 把工作台正在查看的对象（Agent / SSH / RDP 及当前二级视图）实时同步给右侧 AI 副驾驶，
 * 同时为后端动态工具裁剪（WP-2.3）提供结构化的 `payload.protocol` / `sessionId` / `agentId`。
 */
import type { AttachedContextItem } from "../components/AiPanel/context.ts";
import type { SubTabId } from "./workbenchTabs.ts";

/** 工作台当前激活焦点。 */
export type WorkbenchFocus =
  | { kind: "none" }
  | { kind: "agent"; agentId: string; host: string; subTab: SubTabId }
  | { kind: "ssh"; sessionId: number; host: string; port: number; subTab: SubTabId | null }
  | { kind: "rdp"; sessionId: number; host: string; port: number };

const NONE_FOCUS: WorkbenchFocus = { kind: "none" };

let currentFocus: WorkbenchFocus = NONE_FOCUS;
const listeners = new Set<() => void>();

/** 结构相等判断：避免无关重渲染触发重复订阅通知。 */
export function isSameWorkbenchFocus(a: WorkbenchFocus, b: WorkbenchFocus): boolean {
  if (a.kind !== b.kind) return false;
  switch (a.kind) {
    case "none":
      return true;
    case "agent":
      return (
        b.kind === "agent" &&
        a.agentId === b.agentId &&
        a.host === b.host &&
        a.subTab === b.subTab
      );
    case "ssh":
      return (
        b.kind === "ssh" &&
        a.sessionId === b.sessionId &&
        a.host === b.host &&
        a.port === b.port &&
        a.subTab === b.subTab
      );
    case "rdp":
      return (
        b.kind === "rdp" &&
        a.sessionId === b.sessionId &&
        a.host === b.host &&
        a.port === b.port
      );
  }
}

/** 读取当前工作台焦点快照（供 `useSyncExternalStore` 使用）。 */
export function getWorkbenchFocus(): WorkbenchFocus {
  return currentFocus;
}

/** 更新工作台当前焦点；值未变时静默跳过。 */
export function setWorkbenchFocus(next: WorkbenchFocus): void {
  if (isSameWorkbenchFocus(currentFocus, next)) return;
  currentFocus = next;
  for (const listener of listeners) {
    listener();
  }
}

/** 订阅焦点变更，返回取消订阅函数。 */
export function subscribeWorkbenchFocus(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 生成焦点稳定键，用于区分「用户手动叉掉了当前焦点」与「切到了新焦点」。 */
export function workbenchFocusKey(focus: WorkbenchFocus): string {
  switch (focus.kind) {
    case "none":
      return "none";
    case "agent":
      return `agent:${focus.agentId}:${focus.subTab}`;
    case "ssh":
      return `ssh:${focus.sessionId}:${focus.subTab ?? ""}`;
    case "rdp":
      return `rdp:${focus.sessionId}`;
  }
}

/** 把工作台焦点映射成 AI 面板上下文 chip；无焦点返回 null。 */
export function focusToAttachedContext(focus: WorkbenchFocus): AttachedContextItem | null {
  switch (focus.kind) {
    case "none":
      return null;
    case "agent":
      return {
        kind: "session",
        label: `${focus.host} (${focus.agentId})`,
        payload: {
          protocol: "agent",
          agentId: focus.agentId,
          host: focus.host,
          subTab: focus.subTab,
        },
      };
    case "ssh":
      return {
        kind: "remote",
        label: `SSH ${focus.host}:${focus.port} (#${focus.sessionId})`,
        payload: {
          protocol: "ssh",
          sessionId: focus.sessionId,
          host: focus.host,
          port: focus.port,
          subTab: focus.subTab,
        },
      };
    case "rdp":
      return {
        kind: "remote",
        label: `RDP ${focus.host}:${focus.port} (#${focus.sessionId})`,
        payload: {
          protocol: "rdp",
          sessionId: focus.sessionId,
          host: focus.host,
          port: focus.port,
        },
      };
  }
}
