// 表格下方的活动窗口：左键选中的那一行显示主机详情，右键菜单与批量动作都能从这里再触发一次。
// 折叠状态与面板高度落 localStorage，重开应用保持上次布局；读写失败静默退回默认值。
import { useCallback, useEffect, useState } from "react";
import type { SessionRecord } from "../../../lib/sessionTypes";
import type { RemoteTarget } from "../../../lib/remoteApi";
import { canUninstallSession } from "../../../lib/uninstallAgent";
import { ActivityPanel, type ActivityAction, type ActivityView } from "./ActivityPanel";

/** localStorage 键：高度与折叠分开存，单独清一个不会影响另一个。 */
const HEIGHT_STORAGE_KEY = "smartlink.overview.activityHeight";
/** 折叠状态存储键。 */
const COLLAPSED_STORAGE_KEY = "smartlink.overview.activityCollapsed";
/** 默认展开高度（像素）：与手绘稿的 200 px 接近，又不至于挤掉表格两行。 */
const DEFAULT_HEIGHT = 220;
/** 允许的高度区间：与 ActivityPanel 内部 clamp 保持一致，越界值读出来先收敛。 */
const MIN_HEIGHT = 160;
const MAX_HEIGHT = 420;

/** 读一个整数偏好；不存在或解析失败时用兜底值。 */
function readHeight(): number {
  try {
    const raw = window.localStorage.getItem(HEIGHT_STORAGE_KEY);
    if (raw === null) return DEFAULT_HEIGHT;
    const parsed = Number.parseInt(raw, 10);
    if (!Number.isFinite(parsed)) return DEFAULT_HEIGHT;
    return Math.min(MAX_HEIGHT, Math.max(MIN_HEIGHT, parsed));
  } catch {
    // 隐私模式 / 存储被禁用时 localStorage 会抛异常，直接回到默认值。
    return DEFAULT_HEIGHT;
  }
}

/** 读折叠偏好；默认展开。 */
function readCollapsed(): boolean {
  try {
    return window.localStorage.getItem(COLLAPSED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

/** 写偏好；写失败不影响界面。 */
function writePref(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // 存储不可用时只丢记忆能力，拖高与折叠当次仍然生效。
  }
}

export interface OverviewActivityProps {
  /** 当前选中的 Agent 会话（按表格顺序，可能有多个） */
  pickedRows: SessionRecord[];
  /** 命中筛选的远程目标 */
  targets: RemoteTarget[];
  /** 批量选区键集合，远程目标键为 remote-<id> */
  selected: ReadonlySet<string>;
  /** 当前高亮的会话 id；优先展示这一行，其次退回选区第一行 */
  selectedId: string | null;
  /** 最近一次成功连接的目标 id；用来说明远程目标是否已有会话 */
  connectedTargetId: number | null;
  /** 远程目标「编辑」 */
  onEditRemote: (target: RemoteTarget) => void;
  /** 远程目标「删除」 */
  onDeleteRemote: (target: RemoteTarget) => void;
  /** Agent 会话「结束会话」 */
  onKill: (row: SessionRecord) => void;
  /** Agent 会话「卸载」 */
  onUninstall: (row: SessionRecord) => void;
}

/** 选区里第一个远程目标；没有则返回 null。 */
function firstSelectedTarget(
  targets: RemoteTarget[],
  selected: ReadonlySet<string>,
): RemoteTarget | null {
  return targets.find((target) => selected.has(`remote-${target.id}`)) ?? null;
}

export function OverviewActivity({
  pickedRows,
  targets,
  selected,
  selectedId,
  connectedTargetId,
  onEditRemote,
  onDeleteRemote,
  onKill,
  onUninstall,
}: OverviewActivityProps) {
  const [height, setHeight] = useState<number>(readHeight);
  const [collapsed, setCollapsed] = useState<boolean>(readCollapsed);

  // 保存只在改动后触发，首次挂载不重写，避免把损坏的旧值「修」成默认值却看不出来。
  useEffect(() => {
    writePref(HEIGHT_STORAGE_KEY, String(height));
  }, [height]);
  useEffect(() => {
    writePref(COLLAPSED_STORAGE_KEY, collapsed ? "1" : "0");
  }, [collapsed]);

  // 优先级：当前高亮行 → 选区中的远程目标 → 表格顺序第一行；都没有就显示占位。
  const agent = pickedRows.find((row) => row.id === selectedId) ?? pickedRows[0] ?? null;
  const target = agent === null ? firstSelectedTarget(targets, selected) : null;
  const view: ActivityView =
    agent !== null
      ? { kind: "agent", row: agent }
      : target !== null
        ? { kind: "remote", target, connected: target.id === connectedTargetId }
        : null;

  // Agent 动作：休眠会话仍可结束；卸载只对能力表允许的家族出现。
  const actions: ActivityAction[] =
    view === null
      ? []
      : view.kind === "agent"
        ? [
            { id: "kill", label: "结束会话", tone: "danger" },
            ...(canUninstallSession(view.row)
              ? [{ id: "uninstall", label: "卸载 Agent", tone: "danger" as const }]
              : []),
          ]
        : [
            { id: "edit", label: "编辑" },
            { id: "delete", label: "删除", tone: "danger" },
          ];

  const handleAction = useCallback(
    (id: string) => {
      if (view === null) return;
      if (view.kind === "agent") {
        if (id === "kill") onKill(view.row);
        if (id === "uninstall") onUninstall(view.row);
        return;
      }
      if (id === "edit") onEditRemote(view.target);
      if (id === "delete") onDeleteRemote(view.target);
    },
    [onDeleteRemote, onEditRemote, onKill, onUninstall, view],
  );

  return (
    <ActivityPanel
      view={view}
      actions={actions}
      onAction={handleAction}
      collapsed={collapsed}
      onToggleCollapsed={() => setCollapsed((prev) => !prev)}
      height={height}
      onHeightChange={setHeight}
    />
  );
}
